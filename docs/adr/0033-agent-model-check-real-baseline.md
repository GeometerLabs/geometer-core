# ADR-0033: Agent-model check with a real baseline: the host asks the current model, the baseline varies or it does not, nothing is claimed otherwise

Status: accepted, 1 October 2026 (stream R18-C "check", plan R18 step 3, qualification Q56). Implemented in
`crates/geo-host/src/upgrade.rs` (`Cx::drive`, `plan`, `estimate`, the baseline in `phase_a`),
`crates/geo-replay/src/upgrade.rs` (`baseline_agreement`), `crates/geo-host/src/current_model.rs`,
`crates/geo-host/src/app.rs` and `app/outcome.rs` (`model_change_plan`, `allow_model_host`, result words),
`crates/geo-host/src/open.rs` (two routes), `apps/cli` (`--from`, `--from-script`, `--baseline-samples`, `--estimate`)
and `apps/web` (`ModelChange.tsx`, `Checks.tsx`). Evidence: cases `R18-check-baseline-core-host-cli`, `R18-check-web`,
`R18-live-check-real-baseline`, `R18-live-check-hosted-baseline` and `R18-check-qwen3-baseline-smoke` (local, not
required). Builds on [ADR-0029](0029-live-model-upgrade-checks.md) (the check) and
[ADR-0030](0030-model-providers-keys-consent.md) (providers, consent, keys, prices).

## Context

The owner's direction (30 September 2026): the customer's agent-model check is an integrated Desktop feature. A
customer whose agent uses model X wants to know what changes if it uses Y, with nothing to learn. ADR-0029 left the
old model as the project's deterministic stand-in, so "same" meant "same as the stand-in". A real baseline has to
come from the real current model without putting the customer's key into a recording: the agent's own upstream calls
would carry it in headers through the recording double into tapes, and containers keep no route out. A hosted or
sampled model can also disagree with itself, which would make a candidate's difference look like the switch's doing.

## Decision

1. **The host asks the current model.** `--from <backend>` (any backend of the provider stream) is built like the
   candidate (scope `check`, consent, key, prices) and asked between trials by the same conversation driver, about the
   agent's own requests, with the same budgets and seeds. The agent's own live model calls are never recorded. The
   final trial of baseline sample 0 is the baseline run; its tape is the baseline artifact and its `ModelPin`
   (provider identity, revision, tape digest) is the recorded model of the recorded-output replay and of the core
   report. Hosted models keep `revision: None`. No contract changes.
2. **The baseline's own variance decides what may be claimed.** The baseline is sampled as often as the candidate (at
   least twice for a model that is not a script). `baseline_agreement` compares samples with sample 1: `agrees`,
   `unmeasured` (one sample, stated), `varies` or `not_run`. Where it varies or could not run, the scenario is
   reported "the current model itself varies" or "not run", the candidate is not asked, and no core report is
   produced. A candidate's difference is attributed to the switch only where the baseline agreed with itself.
   Nothing says "passed"; sampling is not enumeration.
3. **One budget, an estimate first.** Baseline and candidate calls share one budget. The estimate (expected calls, the
   most it can use, tokens, cost from `Price::{Free, PerMtok, Unknown}`, cost unknown rather than 0) is computed
   before any container starts and shown before the customer agrees; a priced side with the default money budget 0
   and an unpriced side without a token budget are refused up front in words. With a real baseline an unset call
   budget is raised to the calls expected.
4. **Both pins are named.** The JSON, the CLI and the Desktop result name the current and the new model, and say the
   version cannot be verified when a pin has no revision.
5. **The current model is detected, not asked, when it can be.** The host reads the project's source and settings for
   the model name and base URL (never trusting a stand-in address), maps them to a backend spec, and asks ONE plain
   question with the best guess preselected when it cannot be confident; the answer is kept per project.
6. **The Desktop flow starts nothing before the customer has seen the cost.** `model-change/plan` lists the hosts that
   need agreement and the estimate and starts nothing; one agreement per hosted host (scope `check` only,
   `consent::grant`) comes first; "Start the check" repeats every refusal. The candidate defaults from one constant
   that the Model setting's `check` choice replaces.

## Consequences

- "Same" now means "same as the current model, as it answers these requests today", on scenarios where that model is
  steady, and the report says where it is not.
- A real baseline costs as many calls as the candidate, at least twice per scenario; with the default one candidate
  sample that is three times the calls of one side in all, which is why the estimate comes first.
- The baseline is the model's answer to the host's reconstruction of the agent's requests, not the agent's own call:
  streaming agents and provider-specific request parameters are not covered (Deferred D36).
- Detection can be wrong or silent; the cost of that is one question, never a silent wrong baseline, because a
  stand-in address is never turned into a spec.

## Reconsideration triggers

An agent that streams or makes dependent calls per turn; a customer with several models behind one gateway; a measured
spread of hosted models across seeds that justifies a different number of baseline samples; a model proxy reachable from
the tool world (which would allow recording the agent's own calls without a key in headers); the Model setting's
`check` choice becoming the default candidate.
