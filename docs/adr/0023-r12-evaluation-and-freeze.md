# ADR-0023: R12 evaluation harness: equal-budget arms, labels apart from the product, a freeze before the one held-out run

Status: accepted, 29 September 2026 (R12); **the harness and freeze protocol are retired (proposed in ADR-0057 part B, 3 November 2026)**; the full development and held-out evaluations are pending (30 September 2026) and there is no freeze yet. Implemented in `tools/r12_eval.py`, `tools/r12_freeze.py`,
`qualification/r12/`, one env-gated line in `apps/cli/src/main.rs`. Evidence: case `R12-eval-harness` in
[r12.toml](../../qualification/cases/r12.toml) and the development report `qualification/r12/report.md`
(not `geo-qual` evidence). Plan: [R12](../../../docs/engine/plan.md), [§7 item 4](../../../docs/engine/plan.md).
Builds on [ADR-0018](0018-zero-configuration-onboarding.md) (interventions counted per project).

## Context

R12 must show usefulness on repositories the authors did not write, against baselines, with a complete denominator and
no tuning against held-out tasks. The implementers wrote every label available, and the onboarding work was tuned on
the development split. An evaluation that hides either fact would overclaim.

## Decision

1. The harness only calls `geo` (`onboard`, `explore`, `ci`, `run`, `replay`) and reads what it reports. It has no
   per-repository branches; onboarding outcomes come from what `geo` did, and the manifest's recorded failure notes are
   shown beside them.
2. Three arms per repository on one global budget file: the project's own tests (`geo run`), unguided random
   exploration (several seeds, same trial cap) and the default automatic flow. Budgets are identical for every
   repository; per-repository values would be tuning. An entry is flagged when a wall clock cut an arm before its trial cap.
3. Onboarding is measured twice and never conflated: *bare* (checkout only) is the zero-configuration result;
   *scaffolded* keeps qualification-written environment files and counts them as interventions.
4. Labels live in one file per repository, outside the product, each with its evidence and `independent = false` while an
   implementer wrote them. Precision is reported against labels only, with a lower bound that counts unlabelled
   findings as wrong, and every unlabelled finding is listed. Labels added after seeing findings are marked.
5. A freeze manifest records the product commit and digests of harness, budgets, controls, corpus manifests and labels.
   The held-out run is one entry point that verifies the freeze, requires `GEO_ALLOW_HELD_OUT=1`, writes a started
   marker and refuses a second start. Any later change invalidates the claim, and `check` says what changed.
6. Progress lines under `--json` are kept on stderr only when `GEO_PROGRESS=1` (default unchanged), so timing is measured
   by streaming, not reconstructed.

## Consequences

- The development report is reusable and honest about its limits, but it is a measurement of an implementer-labelled
  set, not an independent validation. R12 stays short of any stronger status until independent labels, external
  users and the held-out result exist (Deferred D26).
- Held-out results cannot be tuned against: the harness is frozen first, and the held-out entries never had labels.
- A crash during the held-out run is a coordinator decision (the started marker blocks a silent retry).

## Reconsideration triggers

An independent reviewer labelling the corpus; external users running a candidate; a cohort big enough for intervals;
a real-model tier; a second reference machine.
