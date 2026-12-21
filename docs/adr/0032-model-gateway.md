# ADR-0032: Geometer model gateway for the paid tier

Status: accepted, 1 October 2026 (stream R18-D). Implemented in `apps/model-gateway` (crate `geo-model-gateway`,
binary `geo-model-gateway`). Evidence: cases `R18-gateway-entitlement`, `R18-gateway-privacy` and
`R18-gateway-upstream-tls-admin` in [r18-gateway.toml](../../qualification/cases/r18-gateway.toml). Plan:
[R18, step 4](../../../docs/engine/plan.md). The client side (the `geometer:<model>` backend in `adapters/models`) is built
against this API by another stream. Not `geo-gateway`, the in-sandbox tool gateway.

## Context

The owner's direction (30 September 2026): the paid tier gets rule proposals from a larger hosted open-weight model
through a gateway Geometer runs. A provider (DeepInfra is the example) sits behind it, stays swappable, and the
Desktop app never holds its key. The gateway enforces spend caps and does not log prompts. Not yet chosen by the owner:
the provider account, the billing provider, sign-up, and where the gateway is hosted. This ADR records the service
and what it was qualified against; those four stay interfaces.

## Decision

1. **A separate service, OpenAI-compatible toward clients.** `POST /v1/chat/completions` (non-streaming),
   `GET /v1/models`, `GET /v1/usage`, `GET /healthz`. Clients use standard OpenAI request and response shapes and
   error JSON; Geometer-specific data is only additive (`pricing` and `max_tokens_cap` on models, the `/v1/usage`
   body, two `x-geometer-*` response headers).
2. **Tokens.** A bearer token is `gmg_` plus 256 random bits. Only its SHA-256 is stored (a fast hash is enough for a
   high-entropy secret), compared in constant time, looked up on every request so revocation and account disabling
   are immediate. The secret is printed once by `token issue`.
3. **Entitlement and metering in whole micro-USD.** A price of USD per million tokens is micro-USD per token, so
   cost arithmetic is integer. Before the upstream is called the gateway estimates the worst case (request bytes / 3
   as prompt tokens, deliberately high, plus the full `max_tokens` at the completion price) and refuses with
   `429 spend_cap_reached` if `spent + in-flight reservations + estimate` exceeds the monthly cap. The estimate is
   held as a reservation until the call is metered, so concurrent calls cannot jointly pass a cap. After the call the
   provider's `usage` numbers are charged (rounded up per direction); with none, the estimate is charged and the row is
   marked estimated. A failed or timed-out upstream call writes a zero-cost row and is never charged. The real cost
   can exceed the estimate only if the provider reports more tokens than we estimated; the overshoot is bounded by
   one call and is charged, not hidden.
4. **`max_tokens` is enforced.** Missing becomes the model's configured cap; above the cap is refused (`400`), not
   silently clamped; `max_completion_tokens` is normalized into `max_tokens`; `stream: true` and `n > 1` are refused.
5. **Privacy by construction.** The code path that logs and stores has no field for text: log lines and usage rows hold
   account id, model, token counts, cost, estimated flag, latency and status. Upstream error bodies are dropped
   (a provider error can echo the request). Tests send a unique marker through every path and grep every log line and
   every store file. The provider key is read from an environment variable or a file, wrapped in a redacting type,
   marked sensitive on the header, and never returned or logged. `no_retention` plus `no_retention_body` merge
   provider-specific request fields into upstream calls; which field a provider honours and what it does with it is
   in the provider's terms: check the provider's terms. Nothing here claims any provider's policy.
6. **Upstream is a trait.** `Upstream::chat(&Value) -> Result<UpstreamReply, UpstreamError>`. Implementations: an
   OpenAI-compatible HTTP(S) client (hyper + hyper-rustls, rustls with the `ring` provider, no aws-lc or cmake; system
   roots plus an optional extra CA file) and a deterministic in-process stand-in (`kind = "standin"`) for tests and local
   runs. `upstream_id` per model maps the public id to the provider's, so a provider swap is a config change and clients
   never see provider ids. Timeouts, 5xx and 4xx become 504, 502 and 503 (provider 429) errors that say the caller was
   not charged.
7. **Store: SQLite (rusqlite, bundled).** It is already a workspace dependency (geo-artifacts, geo-host, the Guard), so
   it adds no new crate; it gives atomic multi-row updates, an index on (account, period) for spend sums, and safe
   sharing between the server and the admin CLI (WAL, busy timeout). A JSON-lines ledger would have needed its own
   compaction and locking for the same result. Model of concurrency: one connection behind a mutex; adequate for one
   instance, see consequences.
8. **Accounts and billing are traits** (`Accounts`, `Billing`). Local implementations: admin-created accounts stored
   in SQLite, and `StaticBilling` (the plan stored on the account is the entitlement; nothing is reported). The server
   only depends on the traits.
9. **TLS both ways.** Plain HTTP for a platform terminator (Cloud Run style; `PORT` overrides the listen address), or
   `[tls] cert/key` to terminate itself. The self-terminated mode is tested with a `geo-tls` test CA leaf.
10. **Packaging.** A multi-stage Dockerfile (`apps/model-gateway/Dockerfile`, distroless, non-root). It was not built
    or pushed as part of this decision.
11. **Admin CLI** in the same binary: `serve`, `account create|list|set-plan|disable|enable`,
    `token issue|revoke|list`, `usage report`.

## Consequences

- One process, one SQLite file: no horizontal scaling. The rate limiter and reservations are in memory, so they are
  per instance. A second instance needs a shared store and shared counters.
- Cap enforcement depends on the provider's usage numbers being honest; the estimate is the backstop, not a check.
- Streaming is not supported; a client must ask for a whole completion.
- The privacy guarantee covers what this service writes. Platform request logs in front of it (a load balancer, a
  terminator) are outside it and must be configured not to record bodies.
- TLS mode reads a leaf certificate at start; there is no reload.

## TODO for the owner (recorded here, not in code)

Provider account and its terms on retention and resale through a gateway; billing provider and the `Billing`
implementation (subscriptions or prepaid, how the plan is derived, how usage is reported); sign-up and the `Accounts`
implementation (identity, email verification, token issue through the Desktop app); hosting and its TLS, backups of the
SQLite file and secret storage; the provider model choice measured against qwen3:8b. See
[Deferred D35](../Deferred.md#d35--model-gateway-limits).

## Reconsideration triggers

A second instance or a hosted database; streaming needed by a client; a provider that does not report usage; abuse
that rate limits do not stop.
