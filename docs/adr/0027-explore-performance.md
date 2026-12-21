# ADR-0027: Explore performance: measured phases, barriers instead of timers, verified in-place resets

Status: accepted, 30 September 2026 (stream PF, plan R13). Implemented in
`crates/geo-env/src/{inplace.rs,runtime.rs,gateway.rs,tools.rs}`,
`adapters/boundaries/gateway/src/control.rs`, `crates/geo-host/src/{live.rs,explore.rs,depcache.rs,run.rs,sandbox.rs,retention.rs}`.
Evidence: [live_inplace.rs](../../crates/geo-env/tests/live_inplace.rs), [live_perf.rs](../../crates/geo-host/tests/live_perf.rs),
case `R13-explore-performance`. Builds on [ADR-0004](0004-environment-lifecycle-and-reset.md) (reset receipts) and
[ADR-0013](0013-live-exploration-through-controlled-gateways.md) (quiescence, stalls).

## Context

The owner asked why Explore takes so long. Instrumenting the phases of a trial showed waiting, not computing:
of 14.9 s per trial on a domain agent, 9.4 s was the reset (5.2 s of `docker stop` timeouts on a container whose
process ignores SIGTERM, 3.4 s recreating it), 1.1 s was evidence (0.8 s a fixed sleep) and 0.5 s a fixed sleep in
the reset; the agent itself ran about 4 s. A laptop user and every qualification run pay this per trial.

## Decision

1. Every trial reports its phase times and which mechanism decided each wait (`phases`, `decided_by`), so a claim
   about speed is a measurement in the report.
2. A fixed wait for gateway observations is replaced by a barrier the gateway acknowledges on the observation stream
   (`geo-flush`). The old time stays as the bounded fallback and is reported (`timer`).
3. Waiting for quiescence, acknowledgments and the actor map sleeps on a bell rung by gateway messages. The stall
   bound and hold limit are unchanged, so a stall is still `End::Stalled`.
4. An application container whose own process is a recognised keepalive is reset in place: kill everything outside
   the baseline, then verify the process set, mounts, `/dev/shm` and `docker diff` against the start-up baseline
   (checksums for what the host wrote), removing paths the agent added. A reset is proven, not assumed; anything
   unprovable is recreated and the receipt says why. A container running code is always recreated.
5. `geo run` caches what its install steps changed, outside any home, keyed by image digest, install recipe and
   project revision, pruned by `geo gc`. No image is kept.
6. `GEO_PERF_LEGACY=1` restores timers and recreation for comparison.

## Consequences

- Per trial 3 to 4 times faster on the measured fixtures; a fresh-home tests arm 47 s to 5 s with a warm cache.
  Provisioning and onboarding are unchanged.
- The in-place receipt for an application says what was checked and what was not (the keepalive's own memory,
  kernel state, directory mtimes); it is a different proof than recreation's assumption, not a weaker claim about
  agent code, which never survives.
- The gateway gained a command and a shorter writer tick (10 ms uncontrolled), and the host a bell.
- Cached installs are additive snapshots: unpinned dependencies stay frozen until the entry ages out.

## Alternatives not taken

Keeping pulled images between runs (conflicts with the rule that Geometer removes what it pulled; owner decision,
D30); parallel trials (memory of the 8 GB Docker VM; D30); parallel tool-world provisioning (not cheap; D30).

## Reconsideration triggers

A keepalive form the recogniser misses that matters in practice; an agent state channel the checks cannot see;
the owner approving image retention; provisioning becoming the dominant cost after these changes.
