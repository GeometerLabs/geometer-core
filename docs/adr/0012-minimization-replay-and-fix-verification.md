# ADR-0012: Minimization, portable replay and fix verification

Status: accepted for the pure core (`crates/geo-replay`, proposed evidence in
[r9.toml](../../qualification/cases/r9.toml)), 28 September 2026. Running it on live
R4/R5 findings, replay on a second worker, and fix verification or model-upgrade
experiments driven by the host were **proposed** here. They were accepted in ADR-0016
(live runner, confirmed shrinking, clean-worker replay, fix verification, regressions);
fresh model-upgrade experiments remain proposed. No gate status changed.

## Context

R9 ([plan](../../../docs/engine/plan.md) §4) needs three things. First, shrinking that keeps
setup, bindings, the same violated obligation and its exercise (Q28). Second, a replay
record a clean second worker can run, and that states divergence or incompatibility
rather than claiming reproduction (Q29). Third, fix verification that never calls a
removed endpoint, a disabled rule or an unexercised path fixed (Q30), with model upgrades
kept apart from recorded-output regressions (Q56, capability A40).

The R4 `ReplayRecipe` pins only revision, task, faults and tape. `geo replay` computed
`same_revision` but still reported `property_reproduced` on another revision.

The risks to design out:

- a shrinker that accepts "any failure", so a missing login shows up as a smaller
  witness;
- decision indices that shift when nodes are removed;
- pins that default to a match when a worker cannot report them;
- a fix "verified" by the replay alone after the fix changed the schedule.

## Decision

- **One pure crate over a `Runner`.** geo-replay depends on geo-contracts and
  geo-workloads (purity-checked). Execution happens behind `Runner::run(witness)`, one
  verified reset per run. The same judge and classifiers will run over live runners.
- **Forced decisions by identity.** A witness carries alternative ids
  (`<node>/<occurrence>`, as geo-search derives them from lineage). A forced id is taken
  when offered, and later ones are held back until then. Node removal drops that node's
  ids, and indices never shift.
- **Obligation-preserving judge.** A candidate is accepted only when all of these hold:
  - the same rule digest is violated;
  - no rule that held is now violated;
  - evidence is complete;
  - the forced decisions were followed;
  - every kept node keeps its observed class and status class.

  A kept node newly refused with 401/403 is its own rejection class. Declared setup, its
  inputs and identity slots are never shrunk. A consumer of a removed producer is a
  broken binding, decided without a run. `one_minimal` is claimed only when the last
  round tried every single step with conclusive evidence within the budget. Otherwise
  the result is `smallest_known`, with the reason.
- **Portable replay is one record.** `PortableReplay` pins the rule digest, the revision,
  environment and config, a map of other dependency digests, the workload and seed, all
  decisions, faults, the model pin with its tape, the controlled envelope, node outcomes
  and the criterion. It never carries credential values. `classify` works as follows:
  - Pins are compared both ways, so a missing pin is a change. Any change is
    `incompatible`, and a new rule violation under a changed pin is recorded in `reasons`,
    never as reproduction.
  - A different model version is a behaviour experiment, not a replay.
  - Exact reproduction holds only within the recording's envelope.
  - A missing input or an unverified reset claims nothing.

  `ReproductionState` gained `incompatible`.
- **Fix verification counts only exercising runs.** A run counts toward `no_longer_reproduced`
  only if all of these hold:
  - it started from a verified reset with complete evidence;
  - the regression's rule was evaluated, exercised and satisfied;
  - every requirement was met.

  The default requirement is that each recorded node runs again and stays accepted, or
  stays rejected; its class may change, for example a fixed duplicate becomes a no-op.
  The regression names the neighbourhood trials required, and a diverged replay needs at
  least one. Any violation means `reproduced`. The revision, and the environment and
  config derived from it, may change. The rule meaning and other dependencies may not.
- **Upgrades are two experiments.** `ModelUpgradeReport` holds the recorded-output
  outcome and the fresh-sample counts separately. No fresh sample means `not_evaluated`.
  Labels and models are validated, the budget is enforced, and the only verdict words
  available are violations found, none found in samples, and inconclusive.
- **Contracts are additive.** New records: ReplayCriterion, ControlSource, ModelSource,
  ModelPin, PortableReplay, ReplayOutcome, ShrinkRejection, ShrinkStep, Minimality,
  ShrinkSize, ShrinkReport, ExerciseRequirement, Regression, FixVerdict, FixVerification,
  UpgradeResult and ModelUpgradeReport. Existing records are unchanged except
  `ReproductionState`.

## Consequences

- R9 evidence is `contract_vectors` and `reference_model` only. Q28/Q29/Q30/Q56 are
  shown on finite models, not on live findings or a second machine.
- `incompatible` is a new value of an existing enum. Older geo/2 decoders reject it, as
  they reject `settle` (R6) and the R8a rule families. All current peers are generated
  from one schema.
- Live runs are not deterministic. A shrink accepted on one run may not reproduce, so
  the host must confirm the result with a replay on a clean worker (the `classify` step)
  before calling it a witness. The core does not retry.
- Default exercise requirements are conservative. A fix that correctly rejects a
  duplicate (for example with 409) is inconclusive until the regression allows a
  rejection for that node.
- The R4 `ReplayRecipe` stays for the R4 flow. Findings do not yet carry a
  `PortableReplay` or `ShrinkReport`.

## Evidence and reconsideration

geo-replay's shrink, replay, verify and upgrade tests, the contract vectors in all
three languages, and the purity check; cases `R9-*` in [r9.toml](../../qualification/cases/r9.toml).

Reconsider when:

- the host produces `PortableReplay` for live findings and replays them on a second worker;
- live shrinking needs a nondeterminism or retry policy;
- R7 faults and timers or model alternatives become decisions (the envelope then needs
  those sources);
- incidents (R16) are imported into the same records.
