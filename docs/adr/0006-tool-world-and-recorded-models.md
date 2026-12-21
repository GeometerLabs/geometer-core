# ADR-0006: A controlled tool world behind hostname gateways, with recorded models

Status: accepted, 27 September 2026. Implemented in R4 slices 1–5; evidence in the
[R4 cases](../../qualification/cases/r4.toml).

## Context

Agents act through tools (payments, email, MCP servers) and a model. Testing them needs
effects that can be counted independently of what the agent was told, a way to lose a
reply after a provider committed, and model answers that repeat without calling a paid
provider. Tool semantics (what makes two calls the same action) are business intent and
cannot be inferred from tool names.

## Decision

- Tools and models are declared in `.geometer/tools.toml`; intent keys are declared per
  operation, and an operation without one is planned as "deduplication unsupported".
- One static binary provides the HTTP gateway, stateful doubles and a scripted model
  stand-in. Doubles sit on inner networks; gateways answer on the application's own
  hostnames as network aliases on the internal trial network, so route-to-double is the
  enforcement and other names have no route.
- Effects come from the double's ledger read around the gateway (proven when the contract
  has receipt lookup); a tool reply alone is at most inferred.
- Models are recorded by the gateway (request digest + occurrence) and replayed with no
  upstream; divergence is explicit and never falls back to a live call.
- Per-call rules share one function between Explore (after) and a sandbox Guard (before
  dispatch, in the tool gateway). Other families report Guard unsupported.
- MCP interoperability is checked with the official TypeScript SDK against the doubles'
  server rather than two hand-written ends.

## Consequences

Agents need no code changes: base URLs point at hostnames Geometer answers. The same
evidence (attempts, receipts, approvals, tape) drives rules, findings and replay. Doubles
are simulated fidelity only; https/HTTP/2, provider test accounts, callbacks and stdio MCP
servers are gaps. The scripted model is a stand-in, not a language model: claims about
real-model behaviour need a recorded real provider, which is not exercised (paid).

## Evidence and reconsideration

`R4-gateway-decoder`, `R4-agent-live`, `R4-explore-cli`, `R4-agent-discovery`. Revisit
when TLS interception, provider test accounts or production Guard (R15) are taken on;
a production Guard needs atomic reservations and fail-closed coordination that a
sandbox gateway does not provide.
