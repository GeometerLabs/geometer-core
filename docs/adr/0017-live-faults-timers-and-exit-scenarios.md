# ADR-0017: Live timers, claims and the remaining R7 exit scenarios

Status: accepted, 29 September 2026. Implemented in the recording double
(`adapters/boundaries/gateway/src/double/recording.rs`), `crates/geo-env/src/tools.rs`,
`crates/geo-host/src/{live,explore}.rs`, `crates/geo-rules` and the contract schema.
Evidence is the four live cases added to [r7.toml](../../qualification/cases/r7.toml)
(`R7-live-refund-shipment`, `-repeated-message`, `-expired-approval`, `-stale-worker`).
Builds on [ADR-0011](0011-faults-and-alternatives-as-decisions.md) (alternatives) and
[ADR-0013](0013-live-exploration-through-controlled-gateways.md) (controlled gateways);
extends the recording double of [ADR-0015](0015-recording-double-and-model-proposals.md).

## Context

R7's exit asks for lost-ack refund, repeated message, expired approval, stale worker and
refund/shipment cases with valid controls and real effect evidence, where handled faults
are not bugs. After ADR-0013 only the lost ack was live; the other four were finite
models ([faults.rs](../../crates/geo-search/tests/faults.rs)). Three things were missing:

- a live **timer**: nothing offered a clock event as an alternative, and the recording
  double had no clock (its idempotency lifetime was documented as unenforced for that
  reason);
- a way to **decide** an expiry from evidence: `Approval` and `EffectReceipt` carried no
  clock reading (the R7 ledger gap), so a rule could not tell a valid approval from an
  expired one;
- rule families for **mutually exclusive effects** and **effects that need a live
  resource**.

## Decision

### One mechanism per exit scenario, reusing what exists

| Scenario | Live mechanism |
| --- | --- |
| Refund/shipment | Two actors, check-then-act through the controlled gateway; the handled variant claims the order with a compare-and-set the provider enforces. No fault machinery. |
| Repeated message | The existing `+lost-reply` on a publish is the lost acknowledgment; an at-least-once producer republishes; a consumer ships each message it drains. |
| Expired approval, stale worker | Virtual timers of the recording double as `timer` alternatives; dispatch-time readings in the effect ledger; a fencing precondition as the handled variant. |

### Virtual time lives in the double and is controlled by the host

- The recording double has a **virtual clock** (`now`, starting at 0 after every reset)
  that never follows wall time. A resource expires only when the host permits it.
  - A seeded resource of a collection is armed at reset (`seed_expiry` in `tools.toml`).
  - The resource an effect creates or updates is armed when that effect succeeds
    (`expires` on the operation), so a lease is armed by its acquire.
  - `GET /__geo/timers` lists armed timers. `POST /__geo/expire {timer}` writes the
    expiry fields (`set`, `unset`) to the resource and moves the clock to the deadline.
    Timers and the clock are part of the state digest only for doubles that have any, so
    reset verification covers them and existing digests do not change.
- **The live adapter offers the timers, not the gateway.** At quiescence, when it has
  built the decision from the gateways' held calls, `LiveAdapter` reads the armed timers
  of every recording double that has any and appends the earliest deadline per tool as
  `timer:<tool>.<collection>.<id>:<k>` alternatives (`AlternativeKind::Timer`, boundary
  timer, footprint the tool's namespace with unknown scope, actor `timer`, unknown
  causality). `<k>` counts expiries of the same resource in the trial, so a re-armed
  lease is a new alternative, not a re-offer.
  - Permitting one calls `/__geo/expire` through the same path the host already uses to
    read ledgers, acknowledges `applied` and settles at once, with the declared footprint
    as its access. No gateway, control-channel or protocol change.
  - **Why the host and not the controller:** the controller re-offers whenever its held
    set changes, which can be before another actor's settled call has armed a timer, so
    its timer set can be stale; the host offers only at true quiescence. The gateway would
    also have to poll the double.
  - A timer is offered only while some call is held: it matters because it can change
    what that call does. A timer never opens a decision alone.
  - `run_forced` never takes a timer by default (only ordinary alternatives), so replay
    follows the recorded schedule, timers included.
- **Uncontrolled control.** A scenario with `timers = false` does not offer them: each
  armed timer is listed in `Decision.excluded` as `uncontrolled: timer <tool>/<key>`, and
  the explorer's reach notes carry it. The violation is out of reach and the report says
  the clock was not controlled, as with faults; it is never "satisfied". (The double
  itself cannot expire on wall time, so there is no wall-clock world to run in; the control
  is about what the adapter controls.)

### Dispatch-time readings close the "no clock reading" gap

- When an operation declares `guards`, the double reads, when it dispatches the effect,
  whether the resource the request cites exists with the required fields (an approval that
  is `valid`, a lease whose `token` equals the request's) and records the result and the
  virtual clock in that effect's ledger entry: `readings = {approval_valid: false, clock: 300}`.
- A guard binds only when the request carries the operation's `enforce_if` argument (an
  opt-in fencing check, like a conditional request); the call is then refused with 409
  before any effect, sequence number or ledger entry, and the settlement is downgraded to a
  read. Without it the effect is accepted and the reading is evidence.
- **Contract (additive).** `EffectReceipt.readings: option<map<value>>` (absent encodes
  exactly as before) and two `RuleBody` variants:
  - `exclusive_effects {tool, operations, entity}`: for one entity (the values of the
    entity argument fields), at most one of the listed operations commits;
  - `effect_requires_reading {tool, operation, reading}`: every committed effect carries
    the reading as true.
  Both decide only from independent receipts (`receipt_lookup`), a proven violation stands
  when observations were lost, a missing reading is unknown, never a pass. They are
  parsed from `rules.toml` and shown in plain words in the workspace.
  Readings were not put in `arguments`: `CallBoundApproval` digests the call arguments.
  The engine donor's not-together invariant was not ported; the families are written
  from the receipt model, so there is no provenance record.
- Approvals themselves carry no expiry; the expired approval is a resource of the
  provider's own state with a reading, which is what the rule needs.

### Claims

`requires`/`requires_absent` on an `updates`/`deletes` operation make the recording double
answer 409 with no effect and no sequence number when the target resource does not have the
required state: a compare-and-set the provider enforces atomically with the update. That is
the handled refund/shipment variant and the stale worker's lease acquire.

### Repeated message: a broker double, not a forwarding consumer

The plan suggested the consumer as a tool. A tool binding cannot point at an application
service (tools are doubles; the gateway's upstream is the double), so the queue is a
recording double. The producer publishes (`POST /queues/{queue}/messages`); the consumer
drains it once (`GET`) and ships each message at a shipping double. The lost acknowledgment
is the gateway's `+lost-reply` on the publish, so the producer republishes and the queue
holds the message twice. `ship`'s intent key is the order the message names, so two
shipments are one intent. The handled consumer uses the message id as the shipping
provider's Idempotency-Key. The consumer does not poll (each poll would be a decision).

### Findings and reports

A finding's forced schedule holds timer ids as it holds lost replies; `geo replay` forces
them. A timer is not a `FaultChoice` (that record is the lost reply) and a trial that
expired a timer is labelled `timer expired: ..`. Trial traces show each receipt's readings.

## Consequences

- All four exit scenarios are live in Python and Node, each with a violating variant found
  by the explorer with proven ledger evidence, a handled variant explored with no finding,
  and the fault/timer control excluded and reported as such
  ([Explanation §17](../Explanation.md#17-live-faults-and-timers-r7-exit)).
- The evidence for the R7 exit wording is in place for these cases (requalification is the
  coordinator's), within the limits of
  [Deferred D20](../Deferred.md#d20--live-fault-and-timer-limits-r7-exit): no live crashes,
  lost requests before the effect, partial effects or consumer-side redelivery; virtual
  clocks are per double; a service's own wall-clock timers are still uncontrolled.
- The recording double changed (D's file): additive fields on `Op`/`Spec`, three admin
  routes, none used by existing declarations. Existing digests are unchanged.
- The model in `faults.rs` stays as the finite check and the differential's counterpart.

## Reconsideration triggers

- a crash/restart control (process kill after the provider commit) or a broker with
  visibility timeouts: consumer-side redelivery becomes a fault of its own;
- a second clock (two doubles with related timers) or services with wall-clock timers
  behind a controllable clock;
- expiry of idempotency keys (the double still keeps them until reset);
- source-set DPOR live with timer alternatives: timers are dependent with their whole tool
  namespace and have unknown causality, which is sound and prunes little.
