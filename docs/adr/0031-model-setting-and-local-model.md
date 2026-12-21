# ADR-0031: Model setting and the free local model

Status: accepted, 1 October 2026 (stream R18-B "setting", plan R18 step 2). Implemented in
`crates/geo-host/src/{model_setting,local_model,open}.rs`, `crates/geo-host/src/app/model.rs`, `apps/cli`
and `apps/web/src/screens/Model.tsx`. Evidence: cases `R18-setting-store-and-cli`, `R18-local-model-setup`,
`R18-setting-ui` and `R18-setting-real-ollama-detect` (local, not required); no hosted call and no download of the real
Ollama or any model was made. Builds on [ADR-0030](0030-model-providers-keys-consent.md) and
[ADR-0032](0032-model-gateway.md).

## Context

The owner's direction (30 September 2026): customers choose how Geometer gets model help, easily and automatically, in
the Desktop app. The default is no model and the installed app must keep working with no model and no paid service.
Free: a local model or their own API. Paid: Geometer's hosted models. People should not need to learn concepts.

## Decision

1. **One setting per home with two scopes** (`proposals`, `check`), each `none | local | api | geometer` with a spend
   limit and a remembered first-run answer, in `model-setting.json`. It never holds a key; keys and consent are the
   provider boundary's (ADR-0030), reached through a small `Hosted` trait so tests never touch the Keychain.
2. **Nothing calls a model by default or by accident.** Only an explicit suggest action, `geo rules propose` with a
   usable setting, or a model-change check use a scope. Rule listing, review, Explore and `geo ci` replay stored answers.
   Environment variables override the stored setting for CI; the existing flags override both.
3. **Local setup is automatic and prefers what the person has**: a running Ollama, else an installed one started on a
   private loopback port (`OLLAMA_KEEP_ALIVE=0`, stopped afterwards), else a managed download of the official MIT release
   into the home, pinned by version and sha256 in a manifest in the repository, verified before it is unpacked or run and
   again before every run. It is not bundled with the app. The download uses the system `curl` and `tar` instead of
   adding an HTTP client to the host; the pin, not the transport, is the trust.
4. **Resources are checked before downloading** (disk: model size + 10 GB; memory: 8 GB for qwen3:8b), in words, with
   "Your own API" as the suggestion. The pull is Ollama's own `/api/pull` (streamed, resumable, cancellable).
5. **Consent in plain words, once**, when a hosted option is chosen: code excerpts leave this computer. The choice is
   recorded only after the notice is accepted, per scope and provider host.
6. **Geometer models say "not available yet"** unless `GEO_MODEL_GATEWAY_URL` is configured; the Geometer token is kept
   like a key under the gateway host.

## Consequences

- With no choice the product behaves as before (tested). A stored `local` choice never makes review, Explore or CI call a
  model.
- The pin goes stale: it is a source change, and only macOS is pinned (Deferred D34).
- A server Geometer started is stopped by the process that started it; a crash can leave one running (D34).
- The check scope shares provider consent and keys per host but each scope records its own agreement.

## Source and evidence

Explanation section 31; pinned release provenance in `crates/geo-host/ollama-release.toml` (Ollama v0.35.0, MIT).
Reconsider when Windows or Linux Desktop ships, when a model other than qwen3:8b is offered, or when the owner chooses a
different distribution for Ollama.
