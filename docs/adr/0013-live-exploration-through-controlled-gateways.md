# ADR-0013: Live exploration through controlled tool gateways

Status: accepted, 28 September 2026. Implemented in the HTTP tool gateway
(`adapters/boundaries/gateway/src/{control,hgw}.rs`), `crates/geo-env` (control-channel
plumbing), `crates/geo-host/src/{live,stdio,explore}.rs` and `crates/geo-search` (the
`stalled` end). Evidence is in the live cases of
[r6.toml](../../qualification/cases/r6.toml) and [r7.toml](../../qualification/cases/r7.toml).
This ADR does not freeze the adapter interface for other boundaries.

## Context

[ADR-0008](0008-controlled-exploration-core.md) and
[ADR-0011](0011-faults-and-alternatives-as-decisions.md) built a pure explorer that
permits offered alternatives, including faults. Nothing live offered anything. `geo
explore` ran a fixed plan: a baseline trial, then one lost-reply trial per effectful
operation, armed as a one-shot fault over the gateway's control channel. The plan
([plan.md](../../../docs/engine/plan.md) §7 item 1) asks for the following:

- gateways as R6 adapters that offer, permit, acknowledge and settle with accesses;
- R7 faults mapped to fault decisions;
- two agents contending;
- a Go or JVM protocol probe before the adapter interface freezes.

The risks this design has to avoid:

- **A permit that releases an unspecified chunk of work.** The architecture (§7.2) says
  a permit authorizes a defined boundary.
- **Offering before every actor has spoken.** A call that "appears" after another actor's
  step looks like enabling by it.
- **Holds longer than the caller's own timeout.** They turn into fake lost acks.
- **A stall counted as an explored state.**
- **Actor identities that change between trials** (addresses, connection numbers).
- **Footprints guessed from names.**

## Decision

### The decision point
- A decision point is an HTTP tool call at the tool gateway, held before dispatch.
  That covers REST routes and MCP `tools/call`.
- MCP session messages and transport plumbing pass through. So do model calls: they are
  recorded or replayed, not controlled.
- Postgres traffic and other boundaries are observed, not held.

### Gateway protocol, over the existing control channel
- The gateway offers a `Decision` of every held call. It re-offers whenever the held set
  changes.
- The host permits one alternative with `apply`. The gateway checks the permit: current
  generation, a new command id (a byte-identical retransmission is a duplicate), an
  offered alternative whose call is still held and not yet permitted.
- It acknowledges `applied` before releasing the call, dispatches exactly once, and
  `settle`s after the provider replied.
- A reset releases held calls without dispatch.
- Control messages share the observation writer and sequence but never the lossy
  buffer. One from an earlier generation is not sent.

### Identity
- Alternative ids are `<actor>/<tool>.<operation>:<k>`, where k is the actor's k-th such
  call in the trial. The fault variant appends `+lost-reply`.
- The actor is the calling task. The host maps each actor's container address to it after
  every reset, and every gateway acknowledges the map before the actors start.
- One actor per service: two actors that share an address cannot be told apart, so
  that is refused.
- An unmapped peer is offered as `peer-<address>` with unknown causality.
- Program order is not listed in `enabled_by`, as in the reference adapter.

### Footprints
- Each tool is a namespace (`tool:<tool>`).
- An operation may declare `entity_key` fields in `tools.toml`. They travel to the
  gateway as `FOOTPRINT <op>` routes: no contract field is added, and one key shape
  applies per tool. The call's own argument (or query) values then form an exact key.
- Everything else has unknown scope in the tool's namespace, and an undeclared
  operation is treated as an effect.
- Settlements report the declared footprint, downgraded to a read when the provider made
  no effect: an error, a replayed idempotency key, or an MCP tool error. The provider
  ledger remains the independent evidence of effects.

### Faults
- Effectful calls also offer `timeout_after_effect`: deliver, then drop the reply.
  Explored like any alternative.
- A scenario can exclude faults. Exclusions are listed per decision, not hidden.
- The one-shot faults stay for the uncontrolled gateway (R4 decoder and live cases).

### The live adapter (`LiveAdapter`)
- `begin` performs a verified reset and maps the actors.
- The first `exchange` starts the actors.
- Every exchange returns an offer only at quiescence: every actor held or exited, and
  every permit settled.
- One aggregated decision is open at a time. Its offer order is ordinary alternatives
  first, then the actor with the fewest permits, so the first trial interleaves.
- The explorer's commands pass the same `SessionGuard` as any adapter.
- **Stall and hold limit:**
  - No quiescence within the stall bound, or a call held beyond the hold limit, is a
    `stalled` observation.
  - geo-search ends that trial as `End::Stalled`: counted invalid, never explored, and
    the search halts.
  - The hold limit is two thirds of the shortest tool client timeout the services
    declare (`TOOL_TIMEOUT_MS`), at most 20 s. The fixture agents make that timeout
    explicit.

### `geo explore`
- A scenario is a declared `[[scenario]]` of tasks run together, or a task alone.
- The default is bounded exhaustive search: depth 8, 24 trials per scenario. Seeded
  random walks follow only when that budget ran out.
- Sleep sets and source-set DPOR run only after `geo_search::conformance` passed on the
  live adapter in that environment. The evidence is bound to the gateway version and to
  a digest of the actors and tool bindings, and the report says why reductions are on
  or off.
- **Findings:**
  - Findings keep the Finding/ReplayRecipe shape. The first violating trial per rule and
    scenario is the finding; the others are listed with it.
  - The permitted schedule is stored beside the finding, and `geo replay` forces it.
  - A live fault is recorded as `FaultChoice { decision: fault-drop-response, choice:
    <alternative> }`.

### Stdio adapters
- An adapter process speaks framed geo/2 envelopes. An empty frame ends each reply
  batch; an empty host frame polls.
- `reset` carries the context of the trial it begins and takes no sequence number.
- The Go probe is the first such adapter. The host wrapper forwards envelopes verbatim.

## Consequences

- **What is live now:**
  - lost-ack refunds in both agent languages with idempotent controls (R7);
  - two agent languages contending;
  - an agent and a Postgres-queue worker contending;
  - an operation reached only by re-executing another schedule (Q17);
  - live conformance before a reduction;
  - a Go adapter through conformance, with broken variants rejected.
- The fixed R4 plan is gone. The R4 CLI slice passes on the live explorer: exactly one
  finding per agent and one baseline per task, and replay forces the schedule.
- A trial pays for a verified reset, so scenarios must stay small. The SIGTERM-aware idle
  command and trivial healthcheck in the declarations keep a reset to seconds.
- Attribution by address means one actor per service. Workload nodes that share the
  driver container are not separate actors yet.
- Settled accesses are derived from the declaration the offer used. A consistent
  footprint lie still passes conformance. Only the provider ledger (effects) and the
  observer state can contradict it, and no automatic cross-check exists yet.
- Older findings (no stored schedule) still replay through the one-shot faults.

## Reconsider when

- A boundary other than HTTP tools (Postgres, a broker, a timer, a process crash) becomes
  a decision point.
- Two actors must share one container.
- Tool contracts gain entity keys as a contract field.
- Settled accesses need an independent cross-check.
- A second protocol probe (JVM) or an external adapter ships.
- Flaky live adapters need a retry policy instead of halting.
