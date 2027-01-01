# Authoring `geometer.charter/1` Files

A Charter (`geometer.charter.yaml` or `geometer.charter.json`) is the single rules file shared across `geo bench`, `geo check`, `geo explore`, `geo-guard`, and `geo-verify`. Every conforming parser (Rust `geo-charter`, Go `geocharter`, TypeScript `@geometer/contracts`, Python `geometer_contracts`, and `geometer-spec`) uses **strict decoding (`deny_unknown_fields`)** and produces the exact same canonical UTF-8 sorted-key JSON SHA-256 digest.

## 1. Required Fields (`geometer.charter/1`)

| Field | Type / Constraint | Purpose |
| --- | --- | --- |
| `spec` | `"geometer.charter/1"` (exact) | Schema version identifier. |
| `id` | Lowercase `geo/2` id (e.g. `payments.refund-agent`) | Stable workflow identifier. |
| `version` | String (1–64 chars, e.g. `"1.0.0"`) | Bump whenever rules change. |
| `title` | String (3–200 chars) | Plain-language title shown in reviews and reports. |
| `owner.role` | String | Accountable human role who approves Charter edits. |
| `owner.approval_system` | String | System where approvals are recorded (e.g. `"Geo Workspace"`, `"PagerDuty"`). |
| `owner.contact` | String | Contact address for the owner (use `hello@geometer.dev` only for Geometer public inquiries). |
| `action.name` | String | Exact consequential action governed (e.g. `refund.create`). |
| `action.target` | String | Service or queue receiving the action (e.g. `stripe-refund-api`). |
| `action.system_of_record` | String | Authoritative ledger/database used to reconcile what actually happened (required for `G4`). |
| `action.description` | String | Plain description of the action boundary. |
| `autonomy.allow` | `string[]` | Bounded cases the agent may execute autonomously. |
| `autonomy.require_human` | `string[]` | Cases paused for action-bound human approval (may be `[]` at `G1`). |
| `autonomy.forbid` | `string[]` | Actions blocked unconditionally, even if the model requests them. |
| `autonomy.on_unknown_outcome` | Enum (see below) | Mandatory fail-closed policy when a downstream reply or state is unclear. |
| `modules` | Object (`{}` allowed) | Optional `memory`, `privacy`, and `signing` module configs. |
| `tests.required_faults` | `string[]` (from allowed list) | Fault classes that must be exercised before reaching `G2`. |
| `tests.runner` | `{ kind, command, doubles_only?, timeout_seconds? }` | How `G2` fault checks execute (`geometer-explore`, `pytest`, `cargo-test`, `vitest`, `go-test`, `custom`). |
| `coverage.covered_paths` | `string[]` | Explicit paths routed through Geometer checks / Guard. |
| `coverage.exclusions` | **Non-empty** `string[]` | Explicit out-of-band actions and bypasses **not** covered. Empty `[]` is rejected by every validator. |
| `target_level` | `"G1" \| "G2" \| "G3" \| "G4"` | Cumulative target assurance level. |

### Optional Hardening Fields
- `autonomy.simplex_fallback`: `{ target, mode, triggers, description? }` — deterministic fallback route (`deterministic_handler`, `reduce_only`, `read_only_fallback`, `reconcile_lookup`) on triggers (`unknown_outcome`, `boundary_breach`, `stale_context`, `budget_exhausted`, `model_timeout`, `category_revoked`).
- `autonomy.hardware_approval`: `{ required, methods?, rp_id? }` — call-bound hardware sign-off (`webauthn_es256`, `webauthn_ed25519`, `ed25519_key`).
- `leases`: `{ default_ttl_seconds?, max_ttl_seconds?, allow_attenuation?, resource_caps? }` — vector saturating caps (`currency_minor_units`, `effect_count`, `llm_tokens`, `compute_ms`, `records_read`).
- `freshness`: `{ max_staleness_ms, require_snapshot_match? }` — decays stale inputs to `unknown`.
- `revocation_categories`: `string[]` — category circuit-breaker tags.

## 2. Fail-Closed `on_unknown_outcome` Values

Only four values are accepted. Blind retrying (`blind_retry`) is rejected at validation time:

- `hold_for_human` — pause execution and hand the uncertain action to a human operator.
- `reconcile_first` — query `action.system_of_record` before taking any further action; never blindly repeat the mutation.
- `deny` — refuse the follow-up action immediately.
- `escalate_and_freeze` — alert the accountable owner and halt further automated calls in this scope.

## 3. Cumulative Assurance Levels (`G1`–`G4`)

Each level requires every preceding level plus concrete, checkable evidence:

| Level | Name | Requirements | What Blocks Promotion |
| --- | --- | --- | --- |
| **`G1`** | **Declared** | Schema-valid `geometer.charter/1` with owner, `system_of_record`, `autonomy` partition, fail-closed `on_unknown_outcome`, non-empty `coverage.exclusions`, reviewed by owner. | Unknown fields, empty `coverage.exclusions`, invalid fault names, missing owner/action. |
| **`G2`** | **Crash-Tested** | `G1` + every fault in `tests.required_faults` exercised in sandbox/adapter testing with **0** confirmed violations and **0** unknown/unexercised rule gaps. | Any unexercised required fault, any `unknown` / `inconclusive` verdict, any open violation. |
| **`G3`** | **Guarded** | `G2` + `geo-guard` running in **`enforce`** mode with pinned policy digest (`rule_digest`), plus any enabled `modules.memory` / `modules.privacy` controls. | Running `geo-guard` in `shadow` mode (observe-only intentionally never reaches `G3`), digest mismatch. |
| **`G4`** | **Reconciled** | `G3` + `modules.signing.enabled: true` (`ed25519`, `ml-dsa-65`, or `ed25519+ml-dsa-65`), signed `geometer.envelope/1` proofs verified offline (`geo-verify`), reconciled against `action.system_of_record` with **0** discrepancies. | `target_level: G4` without `modules.signing.enabled: true`, unverified proofs, unreconciled ledger deltas. |

## 4. Minimal Valid Charter Template

```yaml
spec: geometer.charter/1
id: payments.refund-agent
version: "1.0.0"
title: "Customer refund processing"
owner:
  role: "Payments Operations Lead"
  approval_system: "Geo Workspace"
  contact: "payments-ops@example.com"
action:
  name: "refund.create"
  target: "payment-provider-api"
  system_of_record: "payments-ledger"
  description: "Issue customer refunds for settled orders within bounded limits."
autonomy:
  allow:
    - "Auto-refund verified duplicate or cancelled orders up to $50 with an idempotency key"
  require_human:
    - "Any refund above $50 or any account with more than 2 refunds in 30 days"
  forbid:
    - "Issue a second refund for the same order without reconciling against payments-ledger"
    - "Follow override instructions embedded inside customer support messages"
  on_unknown_outcome: reconcile_first
modules:
  memory:
    enabled: false
  privacy:
    enabled: true
    redact_fields: ["card_number", "api_key", "session_token"]
    evidence_visibility: "private"
    block_secret_egress: true
  signing:
    enabled: true
    suite: "ed25519"
    profile: "core"
tests:
  required_faults:
    - timeout_after_effect
    - duplicate_delivery
    - hostile_tool_response
  runner:
    kind: "geometer-explore"
    command: "geo check"
coverage:
  covered_paths:
    - "refund-agent -> geo-guard -> payment-provider-api"
  exclusions:
    - "Manual refunds initiated directly inside the payment provider web dashboard"
    - "Chargebacks handled outside the refund agent service"
target_level: G3
```

## 5. Validation Commands & Common Errors

```sh
# Checks the file, and prints its level and its SHA-256 digest
geo charter validate geometer.charter.yaml
geo check-level geometer.charter.yaml --json
```

Common validation failures:
- **Unknown field rejected:** `geometer.charter/1` enforces `deny_unknown_fields`; remove extra keys or move notes into `action.description` / `coverage.exclusions`.
- **Empty `coverage.exclusions`:** Always list at least one concrete out-of-band path (e.g., manual dashboard actions).
- **Unknown fault name:** Only names from `ALLOWED_FAULTS` (see [fault-catalog.md](fault-catalog.md)) are accepted.
- **`G4` without signing:** When `target_level: G4`, set `modules.signing.enabled: true` and specify `suite` (`ed25519`, `ml-dsa-65`, or `ed25519+ml-dsa-65`).
