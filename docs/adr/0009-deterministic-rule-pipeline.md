# ADR-0009: One deterministic pipeline from declared constraints to candidate rules

Status: accepted, 27 September 2026. Implements the R8a slice of
[plan R8](../../../docs/engine/plan.md#r8--automatic-rules-with-measured-intent-and-quality);
non-live evidence is proposed in [R8 cases](../../qualification/cases/r8.toml). No gate
status changed.

## Context

Explore needs rules beyond the few a developer declares, but business intent is not
inferable: a schema, an API description, a tool contract or a test states some of it,
each with its own scope, and none of it is approved policy. R4 had one hard-coded source
(an at-most-once template per tool intent key) inside `geo explore`. R8a must add schema,
API and test sources, keep every proposal a candidate until reviewed
([architecture §9 and §18.2](../../../docs/engine/architecture.md#9-rules-checkers-and-intent)),
reject invalid bindings visibly (Q26), and never turn an expected mechanism, an
untriggered rule or a baseline violation into a false result (Q23–Q25). Models are R8b.

## Decision

- **One pure pipeline** (`geo_rules::propose`). Source analyzers produce `Proposal`s with
  a `RuleSource` (file, line, analyzer, basis, excerpt, `enforced_by`). `compile`
  canonicalizes, validates against a `Catalog` (stores, tables, typed columns, whether an
  observer can read them, tool contracts), merges equal meaning digests keeping every
  source, binds each candidate per mode and checks it against declared seed rows. The
  host only reads files and the environment plan; model proposals (R8b) and supplied
  candidates will enter through the same `validate`/`compile`.
- **Faithful families, never approximations.** Store constraints compile to four new
  additive state families (`not_null`, `value_domain`, `unique_key`, `reference`) and the
  existing `numeric_bound`/`row_invariant`, with SQL semantics: a null satisfies a CHECK,
  keys with a null are distinct and reference nothing. UNIQUE is not `at_most_once`
  (delete then re-insert is legal). Strict bounds on non-integers, `<>`, expressions,
  partial and expression indexes and multi-constraint disjunctions are rejected as
  `unsupported_semantics`. Stated exemptions (`col = v OR ...`) become `unless`
  conditions. A differential against geo-reference's three-valued CHECK and key
  semantics checks the compilation.
- **Canonical meanings.** One-sided bounds, one numeric form (`0.00` = `0`), sorted and
  deduplicated sets, sorted key columns (reference pairs kept together) and a stable id
  derived from the meaning, so the same constraint from SQL, OpenAPI and a test is one
  candidate with three sources, and different exemptions stay different candidates.
- **Basis and enforcement are recorded, not used to filter.** Sources say whether they
  are declared constraints, contract templates, test assertions or observed regularities
  (none of the last are produced), and which store enforces the constraint itself.
  Store-enforced candidates run like any other; a violated seed state is reported and the
  candidate kept.
- **API bodies bind by name.** A request body binds to the one table named like its
  collection (or its singular), properties to same-named columns; anything else is
  `unbound`. The inference is stated in the excerpt. Test assertions bind only when a name
  is a column of exactly one table; equalities with literals are `fixture_scoped`.
- **Review is per digest, in the host store.** `geo rules review` records `Review`s through
  `activation.rs` as an `Activation` keyed by digest, with the reviewed `RuleVersion`.
  Accept moves to intent reviewed, `--enable-ci` to CI enabled, reject withdraws. Explore
  runs candidates as `candidate_rule` (findings never gate) until CI-enabled, and skips
  rejected ones. Guard shadow and production stay unavailable.
- **Explore uses the pipeline; workload runs do not yet.** Explore runs declared rules plus
  uncovered candidates and reads observer state only when a rule needs it. For tool-only
  projects (the R4 refund agents) the rule set is identical, pinned by a test.
  `geo workload run` keeps declared rules and tool templates.

## Consequences

- A project with a schema gets typed candidates, with sources, without writing rules.
  Most schema candidates on a store that enforces them document intent rather than find
  bugs; candidates from API descriptions and tests are where unenforced intent shows up.
- The SQL reader is a handwritten subset. What it cannot read is a rejection or a note,
  so candidate lists can be smaller than the schema's intent, never wrong about the part
  they state.
- Contracts grew additively (four RuleBody variants, five records/enums); older decoders
  reject the new variants.
- Explore on stateful projects now takes observer snapshots around each trial; this path
  has no live evidence yet.

## Evidence and reconsideration

`geo-rules` tests (`propose`, `rules`), `geo-reference` constraints tests, `geo-host`
rules tests and the CLI `rules_cli` test; cases `R8-rule-contracts-*`, `R8-rule-pipeline`,
`R8-rules-cli`. Reconsider when R8b adds model proposals (validation and provenance must
stay shared), when a store other than Postgres gets an observer (enforcement labels per
engine), when workload runs read observer state, or if held-out evaluation shows
store-enforced candidates add noise without yield.
