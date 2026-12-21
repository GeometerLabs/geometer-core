# ADR-0029: Live model-upgrade checks: two separate experiments, host-side sampling, scripts served to the agent

Status: accepted, 30 September 2026 (stream U9, plan R9 model half, qualification Q56). Implemented in
`crates/geo-host/src/upgrade.rs`, `crates/geo-replay/src/upgrade.rs` (`classify_branch`), `adapters/models/src/lib.rs`
(`Provider::chat`), `crates/geo-env/src/{runtime.rs,tools.rs}` (`EnvOptions::model_scripts`), `apps/cli` (`geo model-upgrade`),
`crates/geo-host/src/app*` and `apps/web` ("Check a model change"). Evidence: cases `R9-live-model-upgrade`,
`R9-model-upgrade-boundary`, `R9-model-upgrade-qwen3-smoke` (local, not required). Builds on
[ADR-0012](0012-minimization-replay-and-fix-verification.md) (the pure upgrade report), [ADR-0015](0015-recording-double-and-model-proposals.md)
(the provider boundary) and [ADR-0016](0016-live-minimization-replay-and-fix-verification.md) (live runners).

## Context

Plan R9: model upgrades have two separate reports: recorded-output replay checks application regressions, and fresh
calls to the new model test behavioural changes within a sampling budget; never say an upgrade passed by replaying
the old model's outputs. The core (`geo_replay::upgrade`) classified runs someone else made; no host flow made the
fresh calls or ran a changed branch. Constraints: only local open-weight models (never a `:cloud` or hosted model),
the agent's containers have no route to the host, an agent's model client times out in seconds while an 8B model can
take longer, and the model must not stay loaded next to live Docker runs.

## Decision

1. Two experiments, two report sections, two claims. The recorded-output replay runs in an environment with no
   model upstream and is labelled an application check. Fresh calls are labelled a behaviour experiment. The report
   has no verdict field and no "passed"; its claims say sampling is not enumeration.
2. The new model is asked by the **host, between trials**, about the agent's own request (from the baseline tape, then
   from the agent's next request), through the existing provider boundary (`Provider::chat`, refusals and budgets on
   every call, seeded, temperature 0, unloaded after each call). The answers are served to the agent through the
   stand-in's conversation scripts, which the environment reloads after every verified reset. The agent's calls then
   run live in the isolated tool world under the same rules. No container reaches the model, so a slow model cannot
   stall a trial, and the gateway image is unchanged.
3. Each sample repeats the trial once per model turn (bounded by `--max-turns`); the answered requests must match
   byte for byte in later trials or the sample is unknown. A cut conversation is never `same` or `changed_rules_satisfied`.
4. Per scenario and sample the class is `same`, `changed_rules_satisfied`, `changed_rule_violated` or `unknown`
   (`geo_replay::upgrade::classify_branch`, pure). "Changed" means different chosen tool calls (name, canonical
   arguments) or different provider-recorded effects; model prose and identifiers are ignored.
5. One budget for the whole check (calls, tokens per call and in all, wall time, cost 0). Exhaustion makes the rest
   unknown and says which limit. Every call is stored with provenance (model, digest, seed, request digest, budget,
   outcome, usage) and a headline goes to the evidence ledger.
6. No contract change: the host report is JSON, and the existing `ModelUpgradeReport` is produced per scenario and
   approved rule from the same runs.
7. The candidate is built before any provisioning, so cloud, hosted and remote candidates are refused before a
   container starts. Only `--from stand-in` (the project's model binding, recorded in the baseline run) is supported.
   *Amended by [ADR-0030](0030-model-providers-keys-consent.md): a hosted candidate is accepted with the customer's
   consent (scope `check`) and a key, cloud names stay refused, and `--from` accepts any backend spec (checked, not yet
   recorded).* *Amended again by [ADR-0033](0033-agent-model-check-real-baseline.md): `--from <backend>` is asked fresh by
   the host and recorded as a real baseline, with its own variance rule; `--from stand-in` is unchanged.*

## Consequences

- A changed branch that breaks a rule is found by executing it (the refund of 80.00 without an approval), not by
  reading a model's text.
- Host-side sampling costs one trial per model turn. A qwen3:8b sample of one scenario took 16 s, 14 s of it in the
  model; provisioning dominates small checks (101 s for the whole run).
- Model-side non-determinism beyond the seed is not controlled (Ollama with temperature 0 and a seed is repeatable
  on one machine; another machine or model version may differ). The digest is recorded so a result names its model.
- The reconstruction answers the agent's requests one turn at a time; an agent whose next request depends on
  something that changes between trials (a timestamp in a tool result) makes the sample unknown, never a claim.

## Reconsideration triggers

A supplied baseline tape or another recorded model; recorded replay against a changed application; a model proxy
reachable from the tool world; measurement across seeds or prompts that would justify a sampling-size claim.
