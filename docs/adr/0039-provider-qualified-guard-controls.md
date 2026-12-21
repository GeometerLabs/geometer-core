# ADR-0039: Provider-qualified Guard controls for one refund operation

Status: accepted, 17 October 2026 (plan package M3, gate R15). Implemented in `adapters/boundaries/guard`
(`upstream.rs`, `receipt.rs`, `reconcile.rs`, `webhook.rs`, `pins.rs`, the engine and the store),
`contracts/schemas/core.toml` (the M3 block), `crates/geo-env/src/tools.rs`, `crates/geo-rules/src/guard.rs`,
`crates/geo-host/src/guard.rs`, the `geo guard` CLI and the workspace Guard screen. Evidence:
[guard-provider.toml](../../qualification/cases/guard-provider.toml) (class `live_owned`). Explanation:
[section 39](../Explanation.md#39-provider-qualified-guard-controls-m3). Limits:
[Deferred D42](../Deferred.md#d42--provider-qualified-guard-control-limits-m3). Builds on
[ADR-0020](0020-guard-runtime.md) (the Guard runtime) and [ADR-0022](0022-tls-tool-endpoints.md) (the test CA).

## Context

R15 qualified the Guard against the recording payments double only. The double keeps idempotency keys forever,
never refuses a reused key with other parameters, has no concurrency rule, no expiry, no asynchronous refund state
and no events; and `ToolContract` said only `receipt_lookup: bool`, so the Guard could not look a receipt up from a
contract and held every uncertain refund. The plan (section 9.3) asks for one refund operation qualified against a
provider's real semantics: key scope and lifetime, duplicate semantics, receipt lookup, webhook ordering,
reconciliation and the eight failure scenarios, with each assumption and unsupported condition recorded. No real
provider account could be created in this session (owner rule).

## Decision

1. **A stateful stand-in, labelled as one.** `tests/standin` is a payments provider modelled on Stripe's public
   documentation (idempotent requests, advanced error handling, webhooks, the refund object and list, read on 17
   October 2026). It serves HTTPS with the geo-tls test CA, labels every reply `X-Standin: not-stripe`, and models:
   saved results replayed with `Idempotent-Replayed: true`; a reused key with other parameters is a 400
   `idempotency_error`; a key in use is a 409 `idempotency_key_in_use`; validation failures are not saved; keys are
   pruned after 24 hours on an injectable clock; refunds start `pending` and become `succeeded` or `failed`; lists are
   newest first with `has_more` and `starting_after`; there is no lookup by metadata (Stripe has none for refunds);
   events are signed (`Stripe-Signature`, `t=` and `v1=` HMAC-SHA256) and can be delivered late, twice or in reverse.
   The open-source `stripe-mock` was checked and rejected: its README says it is stateless and its server only echoes
   the `Idempotency-Key` header ("We don't do anything with the idempotency key", stripe/stripe-mock 98674a1).
2. **TLS to the provider.** `upstream_tls` (CA file and/or the system's roots, a server name, optional SPKI pins as
   `sha256:<hex>`; `geo-guard pin <cert.pem>` prints one). The handshake is completed before any request byte is
   written, so a refused certificate is "not sent", never "unknown", and fail-open never forwards to it. A TLS provider
   gets its own `Host`. rustls with ring, like the gateway and the model adapters.
3. **A structured, versioned receipt declaration.** `ReceiptLookup` (v 1): a by-identity list path, a by-id path,
   the dotted identity field in the provider's record and the call argument it must equal, the status field, which
   states are confirmed, pending and failed, which replies are ambiguous (`409`, `400:idempotency_error`), and the
   paging cursor. It is `ToolContract.receipt` (tools.toml `[tool.operation.receipt]`) and `GuardIntent.receipt`.
   The legacy `receipt_lookup: bool` stays, and is true whenever a declaration is present, so its readers (rules,
   the recording double, intent classification) keep working. Every field added to an existing record is optional:
   existing canonical bytes and bundle digests are unchanged.
4. **Acknowledged is not confirmed.** Under a declaration a 2xx moves the intent to the new state `acknowledged`
   (with the provider's own state as `effect`), reservations stay held, and evidence records `ProviderAcknowledged`;
   only the provider's record, found by a lookup or prompted by a verified event, confirms (`confirmed`,
   `confirmed_by`, a `ProviderReceipt` entry under the decision's subject) or fails it (capacity released). Without a
   declaration the earlier behaviour stays (a 2xx is the provider's own confirmation), and that is said.
5. **Keys from the logical action.** `derive_key` makes the Guard send `Idempotency-Key: geo-<intent>-<epoch>`; the
   intent id is the tenant, provider account, tool, operation and the contract's key fields, not the call's other
   arguments. Shadow never injects it (it records the key it would send). A repeat of an uncertain attempt uses the
   same key only inside the provider's declared retention (`key_lifetime_seconds`) less a margin (a tenth, at most an
   hour), measured from the first dispatch with that key; after it the Guard asks the provider and otherwise holds for
   a person. A definite non-effect (a refused reply, a failed record, a person's `did_not_happen`) starts a new epoch,
   so a provider that kept the old key longer cannot replay an old answer.
6. **Ask before repeating.** For an uncertain intent the Guard looks the record up first (by id when known, else by
   identity, following `has_more`), and repeats only when nothing is found and the key is still valid. An attempt
   younger than the reply timeout is in flight, and a duplicate is held, not sent with the same key. A 409 for a key
   in use is uncertain, not "no effect".
7. **Background reconciliation and events.** `reconcile_once` (every 30 s by default, `POST /admin/reconcile`,
   `geo guard reconcile`) settles uncertain and acknowledged intents from the provider's record; it never sends a call.
   Provider events arrive on their own port, are verified (signature, 300 s tolerance on the Guard's clock),
   deduplicated by event id, matched by record id or by identity, and only prompt a lookup by id: the event's payload
   and order are not trusted. An event about a record the Guard never sent is reported (`provider_effect_not_through_guard`).
8. **Approvals and the provider's commit.** The provider does not check the Guard's approvals. An approval must
   outlive the reply window (`upstream_timeout_ms`) to be used; a record the provider made after the approval expired
   is reported (`approval_lapsed_at_commit`), never counted as prevented. A resend after a lost request needs a fresh
   approval (approvals are single use).
9. **Tool-definition pins (MintMCP-style tool-change policy, A23).** The Guard pins the digest of each MCP tool's
   definition from `tools/list` (JSON or SSE) and of each HTTP operation's ToolContract carried in the bundle
   (`PolicyBundle.contract_pins`). A changed definition holds that tool's calls until a person accepts the change or
   keeps refusing it (reviewer recorded); the first sighting is pinned as unreviewed (trust on first use, said so);
   an unreadable list holds MCP calls. Replies are not rewritten (no tool is hidden from a list).
10. **Default-deny for unlisted tools (Bifrost-style).** `unlisted_tools = "deny"` refuses unlisted routes and tools
    and every MCP method other than the session plumbing and `tools/list`, in every mode, shadow included (recorded as
    the setting's refusal, not a rule's). Absent, behaviour is unchanged; new setups write `deny` and the setup
    question says so.
11. **Readable bodies only.** Form-encoded bodies (as Stripe-style providers take) are read exactly; a repeated key
    or an unreadable body is not decided as if it were empty (a missing amount could otherwise skip an approval rule).
12. **Store schema versions.** The store gets `PRAGMA user_version` migrations in one transaction (version 2 adds the
    M3 columns and tables) and refuses a newer store (formalised in M5, ADR-0041).
13. **An optional real-provider case.** `tests/provider_real.rs` (ignored) and `tools/guard_provider_real.sh` run the
    lost-acknowledgement, duplicate, changed-amount, concurrent and derived-key scenarios against Stripe's test mode
    with an owner-provided key and a second confirmation variable; without them the script reports unexercised; a live
    key is refused. Not required, never run here.

## Assumptions (each one is the stand-in's model of the provider, not a measured fact)

- Amounts are integer minor units (cents); rule thresholds for this provider are declared in the same unit.
- Keys are kept at least 24 hours and may be pruned after; the stand-in prunes exactly at 24 hours.
- A refund's `created` is in seconds on the provider's clock, comparable to the Guard's clock (skew is not modelled).
- The stable identity travels in the refund's metadata (the agent sends it), so the provider's list shows it.
- A refund that is `succeeded` stays so (a later failure of a succeeded refund is not modelled).
- Event signatures follow the documented `v1` scheme; secrets are not rotated during a run.

## Unsupported provider conditions (reported, not handled)

- The provider does not check approvals: a commit after the approval's deadline is reported, not prevented.
- No lookup by metadata: an identity on an unknown payment (no `payment_intent` in the call) cannot be found.
- A provider that never returns a record for an accepted request leaves the intent acknowledged indefinitely.
- Two provider records with one identity (a duplicate made outside the Guard) are reported, not resolved.
- Rate limits (429), API versions, connected accounts, disputes and refunds that need customer action are not modelled.
- Webhooks against a real provider need a public HTTPS endpoint (or the provider's CLI forwarding): not exercised.

## Consequences

- An uncertain refund under a declared contract is settled from the provider's record, usually without a person.
- A provider that keeps keys for less than declared would make a repeat unsafe: the declaration is a promise the
  owner must check against the provider's documentation (D42).
- The evidence ledger now separates acknowledgement from receipt for declared contracts; `geo-evidence`'s derived
  view shows such a refund as "receipt missing" until confirmation, which is the honest answer.
- Shadow deployments set up from now on refuse unlisted tools; existing ones are unchanged.

## Reconsider when

The owner runs the real-provider case (then compare the stand-in's model with the results and correct it); a second
provider is integrated; a provider offers a lookup by metadata or an approval check at commit; webhooks are needed
in production (then a TLS-terminating, public, rate-limited endpoint and secret rotation).
