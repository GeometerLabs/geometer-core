# ADR-0028: Remaining live fault classes: lost request, partial effect, ack loss and crash/restart

Status: accepted, 30 September 2026 (stream F7). Implemented in
`adapters/boundaries/gateway/src/{control.rs,hgw.rs,double/recording.rs}`,
`crates/geo-env/src/{runtime.rs,tools.rs}` and `crates/geo-host/src/{live.rs,explore.rs,replay.rs}`.
Evidence: the in-process gateway tests ([faults.rs](../../adapters/boundaries/gateway/tests/faults.rs)) and the live tests
([live_faults.rs](../../crates/geo-host/tests/live_faults.rs)) over the fixtures
`qualification/applications/r7/{lost-request,partial-effect,crash-restart,broker-redelivery,claim-crash}`, cases
`R7-live-lost-request`, `-partial-effect`, `-crash-restart`, `-broker-redelivery`, `-fault-reductions` and
`R7-fault-gateway` (none is in R7's required cases: they extend beyond the exit). Builds on
[ADR-0011](0011-faults-and-alternatives-as-decisions.md) (faults are alternatives),
[ADR-0013](0013-live-exploration-through-controlled-gateways.md) (controlled gateways) and
[ADR-0017](0017-live-faults-timers-and-exit-scenarios.md) (host-offered timers); performance behaviour is
[ADR-0027](0027-explore-performance.md).

## Context

After ADR-0017 the ledger listed the fault classes that were still only finite models
([faults.rs](../../crates/geo-search/tests/faults.rs)): a request lost before the effect, a partial effect, consumer-side
redelivery with broker ack loss, and a process crash and restart, including a crash between the provider's commit and
the local receipt. `FaultClass` already had every variant (ADR-0011), so no contract had to change. What was missing was
a mechanism per class that a live environment can honour and prove: the fault has to be an alternative the search
permits, it has to be acknowledged and settled with what actually happened, and the evidence has to be the provider's
own ledger, not the agent's account.

## Decision

### One rule for all of them: a labelled alternative, decided by the party that can execute it

| Class | Offered by | Alternative id | What is executed | Settles as |
| --- | --- | --- | --- | --- |
| `timeout_before_effect` | the tool gateway, on an effectful held call | `<call>+lost-request` | the request is not forwarded; the caller's connection is closed | `aborted`, accesses `[]` (the provider saw nothing) |
| `timeout_after_effect` (ADR-0013) | the tool gateway | `<call>+lost-reply` | forwarded, reply dropped | `completed`, the declared write |
| `partial_effect` | the tool gateway, only on an operation that declares `parts` and a request with at least two | `<call>+partial` | forwarded with `x-geo-partial`; the recording double commits a strict prefix of the parts; reply dropped | `completed`, the declared write |
| `ack_loss` | the tool gateway, only on an operation that declares `ack` (instead of a lost request there) | `<call>+ack-loss` | not forwarded; the acknowledgment never reaches the broker | `aborted`, accesses `[]` |
| `crash_restart` | the host adapter, at quiescence, for an actor held at a call | `<held call>+crash` | the actor's process is killed, the gateways drop its held calls, the same command starts again | `completed`, every tool namespace (unknown scope) |

Every alternative has kind `fault` with its `FaultClass` and `of` naming the call it perturbs, so reach counts it as
`fault:<class>`, an injected fault counts only once acknowledged and settled, and a finding's `FaultChoice` records
the class's own decision name (`fault-drop-request`, `fault-partial-effect`, `fault-ack-loss`, `fault-crash-restart`;
the lost reply keeps `fault-drop-response`).

### Which classes a trial offers: the host says, the default is unchanged

- A controlled gateway offers only the lost reply, as before, until the host sends `Apply { geo-faults, <class>+<class> }`
  after the actor map (acknowledged `accepted`, per generation; `none` offers no fault). `LiveOptions::classes` carries
  the set; a scenario declares it with `faults = true` (the default: the lost reply only, so every existing scenario is
  unchanged), `faults = false` (the unsupported control) or a list: `lost_reply`, `lost_request`, `partial`, `ack_loss`,
  `crash` (or the `FaultClass` names). `duplicate_delivery` is refused with a pointer to D31.
- **The unsupported control.** With `faults = false` the gateways are asked for every class and the adapter lists each
  fault alternative in `Decision.excluded` with `excluded: <class> faults are not explored in this scenario`,
  including one `+crash` per actor that could have crashed. The report says the class was excluded; the trial finds
  nothing and reads as "not explored", never as "satisfied". A class a scenario does not name is not offered and not
  listed (it was never requested), the same as before for the lost reply.
- **Operation declarations** live in `tools.toml`: `parts = "<argument>"` (needs `creates`: every part is a created
  resource and a ledger entry of its own, other arguments copied into each, intent from `intent_key`) and `ack = true`.
  They travel to the gateway as `PARTS` and `ACK` pseudo-routes, like `FOOTPRINT`.
- **Replay and verification** derive the classes from the forced ids (`live::classes_in`), so a finding's schedule can
  always be followed; the default policy never takes a fault.

### Lost request (`timeout_before_effect`)

The permit is acknowledged and settled without connecting to the provider. The caller sees the closed connection, the
same signal a lost reply gives (a socket error is how the fixtures' clients experience a timeout; a client that waits
out a timer is not simulated). The violating fixture needs an effect the lost reply cannot cause: an agent that takes an
unanswered refund to have gone through tells the customer. The provider's ledger records, when it dispatches the
notification, whether a refund of that order existed (`guards` with a new `field` so the reading compares a resource
field with a request argument); the existing `effect_requires_reading` rule then proves the premature notice from the
provider's own ledger. No rule family and no contract change were needed.

### Partial effect

Only the recording double can commit part of an operation, so `parts` is a recording-double feature. A request with the
`x-geo-partial` header (set by the gateway for a permitted `+partial`, and stripped from every other request) commits
the first `max(1, n/2)` parts, answers 207 and records no whole-request replay; the gateway drops the reply. With an
idempotency key, part `i` is deduplicated as `<key>#<i>`, so a keyed retry commits only the missing parts: one logical
effect per part only when idempotent, as the finite model says. Without a key the retry ships the first line again.

### Ack loss and consumer-side redelivery

The broker double keeps a message until it is deleted; an acknowledgment is a `DELETE`. The lost acknowledgment is the
gateway dropping that request. It is offered instead of a lost request because nothing else is honest: an ack that the
consumer sees succeed while the broker never got it would need a fabricated provider reply. The consumer treats a failed
acknowledgment as best effort (at-least-once consumers do), the broker delivers the message on the next receive, and a
consumer that ships every message ships twice; the message id as the shipping provider's idempotency key is the handled
variant. There is no visibility timeout (D31).

### Crash and restart

- **Where it is offered.** At quiescence, for each actor that is held at a gateway call, has at least one permitted call
  in the trial (a crash before its first call is a later start) and has crashed fewer times than
  `LiveOptions::crash_budget` (1, the model's `per_actor`). The alternative is `<held call>+crash`: the id embeds the
  call because the ledger requires an id to keep its content across decisions.
- **What it does.** The host kills the actor's processes inside its container (`kill -9` of every process whose
  environment carries the run's `GEO_ACTOR_RUN` marker: killing the local `docker exec` client would leave the process
  running), waits for the local client to end, tells every tool gateway `geo-crash <actor>` (its held calls are released
  without dispatch and cannot be permitted again), forgets the actor's alternatives, and starts the same command with a
  new marker. Durable state is what survives: the tool doubles and the container's disk. Memory is lost. The restarted
  actor's calls are the next occurrences of the same lineage (`refund:2`), stable across re-execution. Its output
  continues the crashed run's.
- **Dependence.** A crash's footprint is a write to every tool namespace with unknown scope, its causality is unknown and
  it is an alternative of the crashed actor, so reductions treat it as dependent with everything; sleep sets prune
  little around it and source-set DPOR falls back where causality is unknown, which is sound. Conformance is run with
  these alternatives (see Explanation section 28).
- **Settlement.** A crash settles at once, like a timer.

## Alternatives considered

- *Consumer-side ack loss inside the `repeated-message` fixture.* The suggested approach; not done. Its consumer drains
  the queue once and never acknowledges, and its counts (21 and 2 schedules, 8 double deliveries) are asserted by the
  required `R7-live-repeated-message` case, so giving it an acknowledging, polling consumer would change a required
  case. `broker-redelivery` is a sibling fixture with the same broker and shipping doubles, one seeded message and an
  acknowledging consumer; a producer is not needed to redeliver a message.

- *Offer every new class on every effectful call.* Rejected: it changes the alternatives, counts and trial numbers of
  every existing scenario. A class is offered because the scenario names it.
- *Crash in the gateway.* Rejected: the gateway cannot kill a process in another container.
- *An ack that the consumer sees succeed.* Rejected: it fabricates a provider reply.
- *A crash alternative per actor with a fixed id.* Rejected by the ledger (same id, different `of`).
- *A new rule family for a missing effect.* Not needed: the provider's dispatch-time reading proves the premature notice.

## Consequences

- All five classes named in the R7 ledger are live in Python and Node fixtures with a violating variant found by the
  explorer with effect evidence from the double's ledger, a handled variant explored with no finding, and a control
  that reports the class as excluded. Each finding's forced schedule holds the fault alternative and replays with
  `geo replay`.
- The gateway control channel gained `geo-faults` and `geo-crash`; `hold` keeps its signature (`hold_with` adds the
  operation traits), so the existing controlled tests are unchanged. `Permit` gained `drop_request` and `partial`.
- Actors are started with `GEO_ACTOR_RUN=<actor>-g<generation>-r<n>` in their environment, all of them, so a crash
  can find them. A container without `sh`, `tr` and `grep` and a readable `/proc/*/environ` cannot have its actors
  crashed (the permit fails and is reported, the trial is invalid rather than wrong).
- The live evidence is small fixtures (one or two actors, two to four calls each) searched exhaustively within depth 8;
  the reductions were run live over one scenario per class.

## Reconsideration triggers

- a broker with visibility timeouts or nacks (redelivery without a lost acknowledgment);
- duplicate delivery injected by the transport (`duplicate_delivery`);
- a crash inside a call (after the request was sent, before the reply), a crash of a service that is not an actor, or
  a crash that keeps the process alive but frozen;
- a restart policy other than immediate, with the same command;
- partial effects for non-HTTP boundaries (a database transaction that commits some statements).
