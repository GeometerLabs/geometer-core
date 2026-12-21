# ADR-0008: Controlled exploration over protocol permits, conservative dependence, reductions gated by conformance

Status: accepted for the pure search core (implemented in `crates/geo-search`, evidence
cases in [r6.toml](../../qualification/cases/r6.toml)), 27 September 2026. Wiring live
adapters (the R5 store and agents) and freezing the adapter interface remain
**proposed**: nothing here claims live exploration.

Amended by [ADR-0011](0011-faults-and-alternatives-as-decisions.md) (28 September 2026):
an actor offering several alternatives at one decision no longer degrades source-set
DPOR (a backtracked actor explores all of them), and enabling by a declared-independent
step is nonconformance like disabling. The rationale below is kept as decided.

## Context

R6 ([plan](../../../docs/engine/plan.md) §4) needs offers and permits, eligibility,
dispatch/settlement, a durable frontier and bounded seeded/exhaustive search, with DPOR
only after finite reference parity (dynamic actors, branches, monitor-sensitive
dependence) and no state merging. The contract already had `Decision`, `Alternative`,
`Footprint` and `offer`/`apply`/`ack` commands (R1), a receiver-side session guard
(Q02) and an exhaustive reference scheduler; nothing chose interleavings. The risks to
design out were a reduction that silently loses a violation (bad dependence, lying
adapters, order-sensitive rules, depth bounds), a permit dispatched twice, and a
"discovered" branch that was really a permuted saved trace.

## Decision

- **Search speaks the protocol.** The explorer drives an `Adapter` (`begin` a verified
  reset, `exchange` envelopes). It runs a `SessionGuard` on the adapter's messages and a
  per-trial ledger: one open decision, one permit per decision, refused before sending
  when stale, duplicate or ineligible. Finite models answer through the same messages,
  so the tests exercise what live adapters will.
- **Additive contract.** `settle` (terminal phase, optional actual accesses) is separate
  from the dispatch `ack`, as §4.5 requires. `Alternative.enabled_by` (option) carries
  enabling causality (spawn, send); absent means unknown. `SearchStrategy`,
  `SearchBudget`, `SearchReach`, `FrontierNode` and `Frontier` make the frontier and reach
  portable records. An R4-shaped alternative still decodes.
- **Stateless re-execution.** Each trial starts from a verified reset (fresh generation)
  and replays the recorded prefix; offers must match (else divergence halts the search).
  Alternative ids come from lineage and occurrence. New operations and actors appear only
  because a trial reached them live. No state is fingerprinted, cached or merged.
- **Conservative dependence.** Same actor or enabling; an empty footprint list is unknown
  everywhere; `unknown` scope conflicts with every access in its namespace, reads
  included; predicates are opaque and conflict with every write there; ranges are
  inclusive and unorderable values may overlap; an order-sensitive monitor watching both
  alternatives forces dependence.
- **Reductions.** Sleep sets need only a valid dependence relation. Source-set DPOR
  (Abdulla et al., POPL 2014, Algorithm 1, with sleep sets) also needs actor labels and
  `enabled_by`; without them, when an actor offers several alternatives at one decision,
  or when an alternative is disabled without running, it degrades the current path and
  all later decisions to full exploration (sleep sets remain) and says so. A race whose
  reversal has no eligible initial makes that decision full.
- **Reductions need conformance evidence.** `Evidence` is created only by
  `conformance::check`: an exhaustive run under the ledger in which every settlement
  reports accesses inside the offered footprints, plus protocol probes (retransmitted
  permit, second permit, unoffered decision, ineligible choice, stale context, out of
  order). The frontier pins a digest of the monitors and evidence; resuming under another
  policy is refused.
- **Bounds are reported, never hidden.** Budgets are trials, permits (replays included)
  and depth. Reach is counts: decisions, unexplored and pruned alternatives, exhausted
  budget, halts, notes. A depth cut voids reduction soundness in the report. Rejected
  evidence halts the search and is not counted as explored; resume retries it. Resume
  never renews a budget; extension is explicit and the depth bound is fixed.
- **Parity oracle is independent.** Generated models run through the reference
  enumeration, exhaustive search and both reductions; trace classes are computed from
  what each step actually touched, not from the engine's dependence relation.

## Consequences

- R6 evidence so far is `contract_vectors` and `reference_model` only. Live claims (Q17
  live, two agent language families, mixed services) need live adapters.
- An adapter that cannot observe its accesses runs exhaustive or random search only.
- A lie made consistently in offers and reported accesses passes the protocol; the tests
  show it losing a violation class. Only an independent observation (e.g. the gateway's
  statements) can catch it; that cross-check is future work.
- Trials are re-executions: reductions cut their number (in the parity runs, exactly one
  complete execution per trace class with exact footprints), but each live trial costs a
  reset.
- The reference model has no locks, blocking, message delivery or timers; source-set DPOR
  degrades rather than implementing lock-aware races.

## Reconsider when

A live adapter implements `Adapter` over the executable protocol; the JVM/Go control
probe exercises the interface before it freezes; blocking operations, message delivery
or model/tool alternatives become decisions; evidence must bind to an `AdapterManifest`
version; or measured trial cost justifies state caching (which would need its own
soundness argument).
