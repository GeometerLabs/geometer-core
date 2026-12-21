# ADR-0005: Disposition of the in-progress R4 gateway and rule work

Status: accepted, 27 September 2026. Review of uncommitted work against
[plan section 6](../../../docs/engine/plan.md#6-what-must-change-in-r0r3). The R4a order
below has landed with [R4 cases](../../qualification/cases/r4.toml); what remains of
R4 is in the gate's ledger gaps.

## Context

Before the trust-layer pivot, R4 work was started on the old R4 scope (typed
observations and value/state checks). It is uncommitted on top of `8b696b6` (R3):

- `adapters/boundaries/gateway`: a static Postgres-wire gateway with transaction
  outcome tracking (committed / aborted / unknown), a framed control channel,
  generation reset and a one-shot `fault-drop-after-commit` via `Command::Apply`.
- `crates/geo-env`: gateway image/collector, observer `StateSnapshot`s read outside
  the gateway, bounded observation buffer option and fault injection.
- `crates/geo-rules`: a typed evaluator for six row-oriented `RuleBody` families with
  unknown/unexercised outcomes, loss downgrade and final-state reconciliation of
  unknown commits; differential tests against `geo-reference`.
- `contracts/schemas/core.toml`: `Condition`, `ConservedTerm`, `Transition`,
  `RuleBody`, `RuleVersion`, `StateSnapshot` (regenerated for Rust, TS and Python).
- `geo run --observe` and `tools/authorized_run.py --parity`.

`geo-qual check` now reports every R0–R3 case as stale (schema, lockfile, reference
and environment inputs changed). That is expected for uncommitted work and is not a
regression claim either way.

## Decision

**Keep** the gateway crate and its outcome tracker, the control channel with
generation fencing and `Apply` faults, the observer snapshot path and the geo-rules
evaluator. They satisfy section 2 rules that the pivot keeps: committed, aborted and
unknown outcomes stay distinct; dropped observations invalidate absence-based claims.

**Re-home** the row-oriented `RuleBody` as one binding kind (SQL state, Explore mode)
under the planned `RuleVersion` / `RuleBinding` split. `RuleVersion` gains a
semantics digest, scope, units and evidence needs; the binding carries mode,
adapters, freshness and coordination. The current `RuleVersion` record is not
the final shape and must not be treated as frozen.

**Restrict `at_most_once`.** Its identity is column equality. Section 18.1 and Q47
forbid deduplicating by argument equality: two legitimate refunds with equal
arguments would be a false violation. The variant stays valid only when its identity
columns are a declared business key. For tool effects the identity comes from a
ToolContract intent key (ActionIntent), not from matching arguments; when no key
exists the result is unsupported deduplication, not Unknown-by-default.
Current tests use `order_id` on a payments/audit table, which is such a key.

**Move** the handled-failure path (`fail=1`) used by the live gateway test to a new
R4-owned fixture, `qualification/applications/r4/shop`. The R3 fixture is restored
unchanged so R3 evidence scope is preserved.

**Park, then close,** two live items: the Q10 lost-commit-reply test (passes after the
TxnEnd naming fix) and the loss test (the collector discarded `gateway.loss`; fixed,
with a deterministic drop fault). See [Deferred D09](../Deferred.md#d09--in-progress-r4-gateway-evidence).

## R4a order after this ADR

Compatibility tests come first; gateway and geo-rules code is not extended until
these land, each regenerating all three language bindings and rerunning R1 cases:

1. `ExecutionContext` tagged union (test trial / production session) and a
   schema/protocol version on Observation and Envelope, with a legacy decoder for
   today's `trial: id` and rejection of Reset under a production context (Q46).
2. `PrincipalContext`, separate from `Actor.principal` and the correlation actor.
3. `ActionIntent` / `ActionAttempt` / `EffectReceipt` identities and `ToolContract`
   with intent-key derivation: two equal legitimate actions, one retried intent,
   two tenants with equal keys (Q47).
4. `RuleVersion` digest plus `RuleBinding` with explicit unsupported modes (Q48 shape).
5. Secret references and redaction in plans and artifacts, including inline service
   env values in `plan.rs` (Q49).
6. Sandbox endpoint policy and tool-binding fidelity labels (Q51, Q52).

## Consequences

Useful evaluator and gateway work survives without being mistaken for the agent
contracts. The SQL binding becomes one evidence source among HTTP/MCP/model ones.
Commits must stage selectively: the workspace-docs relocation (removed monorepo
`docs/*.md`, rewritten `AGENTS.md`) is a separate change from R4 code.

## Evidence and reconsideration

Sources: [gateway](../../adapters/boundaries/gateway/src), [geo-rules](../../crates/geo-rules/src),
[live gateway tests](../../crates/geo-env/tests/live_gateway.rs). Accept this ADR when
the R4a contracts land with R1 reruns and new R4 cases; supersede it if the rule
binding split changes the evaluator's role.
