# ADR-0011: Faults, timer expiries and model responses as offered alternatives

Status: accepted for the pure core (implemented in `crates/geo-reference`,
`crates/geo-search` and `crates/geo-rules`; non-live evidence proposed in
[r7.toml](../../qualification/cases/r7.toml)), 28 September 2026. Injecting these faults
through the gateway into the R5 store and agents remains **proposed**: nothing here
claims live fault exploration. No gate status changed.

## Context

R7 ([plan](../../../docs/engine/plan.md) §4) adds acknowledged before/after-effect timeouts,
retries, redelivery, crashes/restarts, selected timers, partial effects, hostile content
and model branching over recorded alternatives. The architecture requires faults with
acknowledgment and recovery semantics, separate timer/redelivery/timeout capabilities
and no wall clock treated as virtual time (§10.2), and the plan says handled faults are
not bugs and sampling a model is not enumerating it. R4's `geo explore` injected one
host-armed fault per trial (drop the reply of one operation), outside any search. R6's
explorer chose only among schedule alternatives, one per actor, and source-set DPOR
degraded whenever an actor offered more than one. The risks to design out: randomness
that cannot be replayed or reduced soundly, a fault counted as tested without being
acknowledged, a crash declared narrower than what it releases, an uncontrolled timer
silently treated as "never expires", a text filter standing in for a business rule, and
the same effect counted twice because it was observed twice.

## Decision

- **Every fault, expiry and data value is an offered alternative.** An adapter offers
  them in the decision where they can happen, with footprints like any alternative:
  a `fault` of one `FaultClass` names the ordinary alternative it replaces and the actor
  it hits; a `timer` expiry belongs to a `timer:<name>` actor and carries its virtual
  deadline; a `data` value (a recorded model response, a retrieved document, a tool
  output) carries its slot, label and `recorded`/`sampled` source. The explorer permits
  them like any other choice, so they replay from a prefix, persist in the frontier and
  fall under the same reductions. No random fault injection.
- **Additive contract.** `Alternative.kind`, `FaultClass`, `ChoiceSource`,
  `AlternativeKind`, `ChoiceReach` and `SearchReach.choices` (both optional). The fault
  classes are the ones the reference implements; redelivery is a consequence of ack loss
  and crash, not a class.
- **Acknowledged or not counted.** Reach counts each class offered at distinct decisions
  and explored in valid trials; the ledger already invalidates a permit never dispatched
  or settled, so an explored fault was acknowledged. Being explored is not a finding: a
  finding still needs a rule violation with effect evidence.
- **Unsupported controls are explicit.** A timer whose clock the adapter cannot select,
  a fault it cannot inject and a request with no recorded response are excluded with a
  reason (`Decision.excluded`, or an `excluded` observation when nothing else can move).
  The explorer keeps the reasons as notes across resume. A search with exclusions says
  what it could not reach instead of implying the excluded behaviour cannot happen.
- **Virtual time only by selection.** In the reference, only expiries advance the clock
  and only the earliest armed deadline is due. Arms, cancels and expiries all write one
  shared clock key: cancelling one timer can make another due, and timer-level pruning
  is not worth that risk.
- **Crash footprints cover what the actor owns.** A crash declares the actor's private
  state and every queue of a message it holds (which it redelivers); conformance rejects
  a crash that reports more. Faults under a shared budget write a `faults` key.
- **Enabling is checked like disabling.** An alternative that newly appears after
  another actor's step, with `enabled_by` known but not naming that step, while declared
  independent of it, is nonconformance. R6 checked only disabling; receives, redelivery
  and timers make enabling by other actors common.
- **Source-set DPOR explores an actor's alternatives together.** Source-set members are
  actors; a backtracked actor explores every alternative it offers at that decision, and
  an alternative that vanished because its own actor ran is a road not taken, not a
  disabling. Disabling by another actor still degrades. This relaxes ADR-0008's rule that
  several alternatives per actor degrade; it is accepted on reference parity (300
  generated fault models, R6 parity on 600) and stays falsifiable by it.
- **Recorded is not enumerated; sampled is a separate experiment.** Recorded and sampled
  values may not share a decision; reach notes say a recorded set is not the source's
  output space and that sampling is not enumeration. An unrecorded request is never
  answered live.
- **Business rules are the oracle.** Hostile content is an input alternative; a finding
  comes from the rules (allowlist, approval, at-most-once) on provider receipts, never
  from the text. Rules count logical effects per provider effect (`logical_receipts`),
  so a handled retry or redelivery is not a false duplicate; conflicting receipts of one
  effect are unknown.

## Consequences

- R7 evidence so far is `contract_vectors` and `reference_model`. The exit cases
  (lost-ack refund, repeated message, expired approval, stale worker, refund/shipment)
  exist as finite models with valid controls; their live versions need the gateway's
  faults offered as decisions on the R5 store and agents.
- The reference model grew moves, queues, timers, leases and choices; plain models
  enumerate exactly as before (R6 parity statistics unchanged).
- Fault budgets bound state spaces (one fault per actor in the tests); a budget is part
  of the explored scope, like the depth bound.
- An adapter that cannot declare what a crash releases, or when a receive became
  eligible, fails conformance and gets no reductions.
- Receipts without a stable provider effect id cannot be deduplicated: two such receipts
  of one intent stay two effects.

## Reconsider when

A live adapter offers fault alternatives (gateway timeouts, broker redelivery, process
crashes); approvals carry expiry evidence on a declared clock; recorded tapes hold several
responses per request; fresh sampling with cost budgets is added; lock-aware races replace
degradation on disabling; or measured pruning shows the shared clock key costs too much.
