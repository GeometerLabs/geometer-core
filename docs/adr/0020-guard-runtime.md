# ADR-0020: A separate Guard runtime, shadow before enforce

Status: accepted, 29 September 2026 (R15). Implemented in `adapters/boundaries/guard`
(the `geo-guard` binary and library), `crates/geo-rules/src/guard.rs`,
`crates/geo-host/src/guard.rs`, the `geo guard` CLI, the workspace Guard screen and the
Guard records of the contract schema. Evidence is
[r15.toml](../../qualification/cases/r15.toml); it is `live_owned`, not independent and not
production evidence. Builds on [ADR-0009](0009-deterministic-rule-pipeline.md) (rule
review) and the sandbox Guard prototype of Explanation section 6.

## Context

Until R15 the Guard was a prototype inside the sandbox tool gateway: per-call rules decided
before dispatch against the test double's approval list, with no identity, no durable state
and no production posture. The workspace needs a deployable Guard that outlives the Desktop
app, is honest about where it protects, and decides with the same rule versions Explore uses.

## Decision

- **A separate process, not a host feature.** `geo-guard` is its own crate and binary over the
  gateway's HTTP code and a SQLite store. The host (CLI, workspace) is the control plane: it
  proposes, builds bundles, writes configuration and inspects through an admin port. It does not
  proxy traffic. The gateway crate stays std-only and musl-built for sandboxes; nothing durable
  was added to it.
- **Immutable, content-addressed policy bundles built from reviews.** A new `PolicyBundle`
  record; only rules reviewed to `guard_shadow` or `production` for their exact digest enter
  it (Q67). Everything is re-verified on load and rollout. Enforce needs `production` reviews
  and is a separate explicit confirmation; setup never starts or deploys anything.
- **Same decision function, two modes.** `calls::decide_call` is the rule semantics; shadow
  forwards once and records the would-result and never claims prevention; enforce refuses
  before dispatch. Shadow writes no enforcement state.
- **Identity is the credential.** Per-agent credentials from the Guard's config (hashed), a
  separate admin port and credentials for approvals, the provider credential held by the
  Guard. Principal, delegation and tenant never come from arguments or headers.
- **One atomic admission.** Fence generation, kill switch, approval consumption, limit
  reservations, intent claim and the dispatch record commit in one SQLite transaction; SQLite
  is the coordination point for replicas on one file (`BEGIN IMMEDIATE`, conditional updates).
- **Limits are policy, not a new rule family.** `GuardLimit` lives in the bundle with a
  reviewer. Adding a `RuleBody` variant would have broken every exhaustive match in
  `geo-rules`, the proposer templates, the story renderer and the explore declaration reader
  (files other streams own) and needed an Explore evaluation to keep the same-rule promise.
  The cost: Explore does not evaluate limits (deferred D23).
- **Approvals as a companion record.** `ApprovalRequest` and `ApprovalConsumption` are new;
  the existing `Approval` is unchanged so no struct literal elsewhere had to change.
- **Fail policy is declared per operation and cause; the default is fail-closed.** Fail-open is
  a recorded bypass. A late evaluation is `async_check`, never prevention. Fail-open is not
  honoured where it would repeat an uncertain irreversible action or forward to an unreachable
  provider.
- **Uncertain outcomes are never repeated.** The intent ledger keeps `dispatched` published
  before sending; recovery is receipt lookup, the provider's idempotency key, or a person.
- **Reads are refused, not guessed.** Unlisted routes, prefix matches, unreadable or batched MCP
  bodies are refused in enforce; the boundary statement says what the Guard does not see.
- **Automatic-first, decide-once setup.** The host proposes from reviewed rules and tool
  contracts and asks one question with a recommended default. Production stays an explicit
  decision.

## Consequences

- Guard is only as complete as credential and network control; direct provider credentials
  bypass it and the status says so.
- Rules that need provider coordination (a check-then-act across writers, a fence at the
  provider) are reported, not approximated.
- The plain-HTTP upstream limits real use: TLS to the provider needs a terminating sidecar or
  the TLS work in D23.
- Approving through a signed notification makes the shared secret the approval authority for
  that channel.

## Reconsider when

A production deployment (R12/R13), a real provider with an idempotency contract or receipt
lookup to qualify against, a second host on one store, a measured latency budget, or a request
for limits in Explore (then add the rule family with its Explore evaluation).
