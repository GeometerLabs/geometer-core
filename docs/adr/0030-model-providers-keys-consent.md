# ADR-0030: Model providers, keys and consent

Status: accepted, 1 October 2026 (stream R18-A "provider", plan R18 "Model choice: free and paid tiers"). Implemented in
`adapters/models/src/{lib,openai,consent,keys,pricing,standin}.rs`, `crates/geo-replay/src/{replay,upgrade}.rs`,
`crates/geo-host/src/{rules,upgrade,app}.rs` and `apps/cli`. Evidence: cases `R18-provider-openai-boundary`,
`R18-replay-unversioned-models`, `R18-provider-host-cli` and `R18-provider-openai-qwen3-smoke` (local, not required),
all against an in-process stand-in server; no hosted call was made. Amends [ADR-0015](0015-recording-double-and-model-proposals.md)
(no hosted backend) and [ADR-0029](0029-live-model-upgrade-checks.md) (local candidates only).

## Context

The owner's direction (30 September 2026): a model is never required; the default is deterministic rule sources only. The
free tier is a local open-weight model or the customer's own OpenAI-compatible API; the paid tier is rule proposals from a
larger hosted open-weight model through a gateway Geometer runs (another stream builds it). The model-upgrade check must
also accept the customer's own hosted model. The provider boundary could not reach any hosted API by design (plain HTTP,
refusals of `https`), so a hosted model needs a new backend and, because repository text leaves the machine, consent, keys
that do not leak, money budgets, and an honest statement of what a hosted model's identity proves.

## Decision

1. **Backends.** Keep `scripted` and `ollama:<model>` unchanged. Add `openai:<model>@<base_url>` (any OpenAI-compatible
   chat-completions API, including a local Ollama's `/v1`) and `geometer:<model>` (the gateway; its URL comes from
   configuration and there is no default until the owner chooses hosting, so it is `unavailable`, "Geometer models are not
   available yet"). One implementation serves both: hand-rolled HTTP/1.1 over std sockets and rustls with the `ring`
   provider (no aws-lc, no cmake), system trust roots and an optional extra CA file, bounded bodies and deadlines on every
   read and write; plain `http` only on loopback.
2. **Cloud names are refused unconditionally** (owner's standing rule), through every backend, also `openai:` at a local
   Ollama, which is additionally asked whether it lists the model with a remote host.
3. **Consent.** A model that is not on this machine is refused unless the customer agreed for that scope (`proposals` or
   `check`, separately) and that provider host. Agreement is stored in the Geometer home, or given per run
   (`--allow-hosted-model`) or for CI (`GEO_MODEL_CONSENT`). The refusal says in plain words that text leaves the machine
   and how to allow it. Checked when the provider is built, hence before any container starts.
4. **Keys.** Stored by provider host: macOS Keychain (generic password, service `dev.geometer.model`), else a 0600 file in
   the home (a documented gap); CI reads the environment (`GEO_MODEL_API_KEY` or `--model-api-key-env`). The key is a type
   without `Display`/`Serialize`; every failure string and answer is scrubbed of it; nothing persists it. A key never
   implies consent.
5. **Budgets and prices.** The money budget stays 0 by default. Prices are integers (USD micros per million tokens) from
   configuration, the environment, the home, or the gateway's `/models` entry, whose shape is defined once, in [Explanation section 32](../Explanation.md#32-geometer-model-gateway-for-the-paid-tier-r18) and ADR-0032. An unknown price requires an
   explicit token budget, and its cost is reported as unknown ("billed by your provider"), never as 0.
6. **Identity.** A hosted model has no verifiable revision: `ModelPin.revision` stays `None` and the provider host is in
   `model` (`openai:<host>/<model>`). No contract change. A local Ollama (also behind `/v1`) keeps its weights digest.
7. **Replay semantics.** A fresh call to "the same version" requires a revision on both pins; otherwise the replay is
   incompatible with "model version not verifiable (no revision)". Two unversioned pins with one name are "not an upgrade"
   only as the same name, and reports say an unversioned baseline or candidate cannot be tied to a version. Tape replay
   still works by the tape's digest.
8. **Qualification is free.** Tests use an in-process OpenAI-compatible server (plain loopback and TLS with a geo-tls test
   CA) behind a `standin` feature; one optional local case runs the installed Ollama through `/v1`.

## Consequences

- No-model, local-model and own-API use need no Geometer service. The paid tier needs only the gateway URL and a
  sign-in token stored like any key, and the gateway's `/models` may return prices.
- A hosted result is attributable to a provider and a model name but not to a version; the report says so. "Same model"
  across two days of a hosted API is not a claim Geometer makes.
- Consent per scope means a customer who agreed to rule suggestions is asked again before a check sends agent traffic.
- Keys on non-macOS systems sit in a private file until a Secret Service or Credential Manager store exists (D33).
- Budgets in tokens are estimates before the call and the provider's counts after; a provider that does not report usage
  is marked estimated.

## Source, evidence and reconsideration

Explanation [section 30](../Explanation.md#30-model-providers-keys-and-consent-r18); limits [D33](../Deferred.md#d33--model-provider-limits-r18).
Reconsider when the owner chooses gateway hosting (a default URL), when a provider needs a non-OpenAI wire format, or when
a revision can be attested for a hosted model.
