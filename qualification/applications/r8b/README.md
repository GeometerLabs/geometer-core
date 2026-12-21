# R8b labelled fixtures (smoke-level measurement)

Six small TypeScript/Postgres applications ported from the SDK's seeded-bug
examples (provenance/ports/sdk-seeded-examples.json), renamed neutrally, with
every comment line removed (the donor comments name the seeded bug) and the
SDK's exploration harness (controlled-runner.ts) left out. Each has a
qualification-owned `compose.yaml` (one Postgres initialised from `db/`) so the
environment plan attributes its SQL to a store.

`labels.toml` in each fixture lists the rules the fixture intends, in the
pipeline's own wording (`geo rules propose` descriptions), and plausible rules
that are neither counted as correct nor as wrong. The labels were written by
the implementer of the R8b pipeline, not independently (qualification.md §3):
this is smoke-level evidence, not the R8 exit's frozen held-out evaluation.

Split: `coupons` is the development fixture (used to check the pipeline end to
end before the prompt was frozen); the other five are the evaluation set.
