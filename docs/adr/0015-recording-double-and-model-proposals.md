# ADR-0015: A recording HTTP double for declared tool APIs; model proposals behind a budgeted provider boundary

Status: accepted, 28 September 2026. Implemented. Evidence:
- the recording double through non-required agent corpus cases
  ([agents.toml](../../qualification/cases/agents.toml): `R4-agent-corpus-domain-explore`);
- R8b through `R8-model-proposals`, `R8-false-positive-controls` and the non-required
  `R8-model-local-measure` ([r8.toml](../../qualification/cases/r8.toml)).

## Context

Only the two tiny-agents implementations (one design, one organisation) ran live: the
tool world's doubles spoke Geometer's own payments/email API. Domain agents (code review,
payments, ticketing) call a real provider's REST API, so they could only be read
statically. Most of them take the provider's base URL from configuration, and
self-hosted variants (GitHub Enterprise, GitLab) are routinely plain HTTP.

R8b asks for optional model proposals from code, tests and schema. The constraints were
explicit budgets, recorded provenance, fallback, and no model deciding correctness or
activating anything. No paid or hosted model may be used; local open weights (Ollama
`qwen3:8b`) are allowed.

## Decision

**Recording HTTP double.** `double = "http"` in `tools.toml` runs the gateway's double
from a declared spec instead of code. The spec is carried as the binding's seed
(`double:spec`), so it enters the environment digest, and it reaches the container in
`GEO_DOUBLE_SPEC`.

- Operations are templated routes (`POST /api/v3/repos/{owner}/{repo}/pulls/{pull_number}/reviews`).
  Each either creates/updates/deletes a resource of a named collection (an effect in the
  independent ledger, whose arguments are the body plus path parameters) or
  lists/gets resources (effect-aware reads).
- Other requests are answered from fixtures keyed by the concrete `METHOD /path`, else 404.
- Every request is kept in a request log with request/response digests.
- Declared idempotency keys replay a response, or refuse a key reused for a different
  request with 422.
- Operations with an MCP name are also MCP tools.
- The Geometer API is the payments double's, so receipts, reset verification,
  approvals and the Guard are unchanged.
- The HTTP gateway resolves operations with the double's own matcher (one hook), so both
  name the same operation.

**Onboarding.** Agents are pointed at the tool world only through their documented
plain-HTTP base-URL settings (environment or configuration in the declarations
directory), never by changing their source. When the source hard-codes a TLS endpoint or
builds its client without a base URL, the entry is recorded as a failed onboarding with
the reason and read statically.

**Model proposals.**
- **Provider boundary.** `adapters/models` (`geo-models`) has a trait with two backends:
  - a deterministic scripted stand-in, for required cases;
  - local Ollama, plain HTTP on loopback, with `think:false`, JSON format, seed,
    `num_predict`, `num_ctx` and `keep_alive:0`.
- **Refusals, checked before anything is sent:**
  - `:cloud`/`-cloud` names;
  - models Ollama lists with a remote host or without local weights (fail closed);
  - non-loopback endpoints, unless `--allow-remote-endpoint` (a user decision);
  - any `https` endpoint (there is no TLS client). *Superseded in part by [ADR-0030](0030-model-providers-keys-consent.md): the `ollama:` backend still refuses `https`, but separate OpenAI-compatible backends reach hosted providers, only with consent; cloud names stay refused unconditionally.*
- **Budgets:** estimated prompt tokens (before the call), output tokens, wall time and cost.
- **Failures** are outcomes (`unavailable`, `refused`, `over_budget`); the caller falls
  back to deterministic candidates.
- **Prompt and parser.** The pure prompt and parser live in `geo-rules`
  (`propose::model`). Proposals must name declared tables, columns and operations and cite
  lines they were shown. They go through the same `compile()` as every other source.
  - A valid proposal is a candidate with the new `RuleBasis::model_proposal`
    (`candidate_rule`, review per digest).
  - Anything else is a counted rejection or an invalid answer.
- **Persistence and replay.** `geo rules propose --model` persists each call by request
  digest: backend, model, seed, budget, digests, usage, outcome and the answer. `propose`,
  `review` and `geo explore` replay that answer and never call a model. A changed source
  changes the digest, and the stored answer is reported as stale.

## Consequences

- **Domain agents run live**, their effects proven from the double's ledger:
  - a TypeScript GitHub Action (ChatGPT-CodeReview);
  - a Python CLI agent (pr-agent).

  The double simulates only the subset of GitHub those agents read. It is not GitHub,
  and its fixtures are qualification-owned setup interventions. Agents whose tool clients
  cannot be configured stay static, with the reason recorded.
- **Discovery.** Static discovery attributes tools only through URL-valued settings.
  An agent configured by host name (`GHE_HOST`) gets baseline trials only.
- **Contracts.** `RuleBasis` gained a value. Older peers reject it, as with other
  additive variants.
- **Measurement is smoke-level only.** The labels on the six ported fixtures are the
  implementer's, not independent, and the fixtures are not a held-out repository split
  (R12).
- **Models remain optional.** Nothing requires a model to start a campaign, and a model
  never decides a verdict.

## Reconsider when

- **Provider-accurate doubles.** A domain agent needs behaviour the route-set model
  cannot express, e.g.:
  - server-sent events;
  - pagination that depends on state;
  - webhooks back to the agent.
- **More than smoke-level R8b.** A held-out repository split with independent labels
  exists (R12), or a user approves a hosted model. A hosted model would need a separate
  backend with its own consent and cost accounting; it is not an option of this one.
  (Built in R18 as separate backends: [ADR-0030](0030-model-providers-keys-consent.md).)
