# ADR-0045: Advisory action suggestions that carry no authority

Status: accepted as an experiment, 17 October 2026 (stream "stability", plan D1, section 13). Implemented in
`contracts/schemas/core.toml` (the D1 block), `crates/geo-host/src/suggest.rs`, one read-only route in
`crates/geo-host/src/open.rs`, `guard::admin_get_each` (appended to `crates/geo-host/src/guard.rs`),
`apps/web/src/screens/Suggestions.tsx` (on the Guard screen) and `tools/decide_measure.py`. Evidence:
`qualification/cases/decide.toml` under gate R15, never in `required_cases`. Explanation:
[section 46](../Explanation.md#46-advisory-action-suggestions-d1). Limits:
[Deferred D49](../Deferred.md#d49--advisory-suggestion-limits-d1).

## Context

Plan section 13 proposes optional advice for one situation: a refund the Guard sent whose result is unknown should
be reconciled before anyone considers a retry. The plan requires that advice is neither an approval nor a dispatch,
that a chosen action is still evaluated by the Guard on current state, authority and exact arguments, that a policy
or evidence change makes advice stale, that accepting advice cannot mint authority, deploy policy, refresh a baseline
or confer execution rights, that model text cannot upgrade an unchecked suggestion to permitted, and that missing
advice never stops a qualified control path.

## Decision

1. **The record cannot carry permission.** `ActionSuggestion` has a proposed step, alternatives, cautions,
   assumptions, an expiry, evaluated and unsupported constraints, a `basis` digest and a status (`current`, `stale`,
   `unavailable`); it has no approval, permit or dispatch field. Model wording is a separate `model_text`.
2. **Choices are checked without the suggestion.** `suggest::evaluate_choice` is the per-call rule function on the
   chosen call's exact arguments and the current approvals; its signature has no suggestion parameter, so following,
   ignoring or "accepting" advice cannot change whether a call is allowed. The Guard runtime is untouched.
3. **Staleness by basis.** The basis digests the policy version, the intent record (its state and call, so its
   amount), the intent contract and the approvals of that call. A different basis or an expired suggestion is
   `stale`, and the screen says why.
4. **Outside the control path.** Suggestions are computed on request, read-only, from the running Guards' intents,
   approvals and the active bundle file, through a separate route; the Guard view does not call it, and when nothing
   can be read the panel shows nothing.
5. **Measurement is a labelled harness.** `tools/decide_measure.py` compares reviewed cases with and without advice
   (time to reconcile, reviewer actions, violations, model cost) and labels unreviewed or non-independent input as
   supporting no conclusion; the follow rate is reported apart and never as usefulness.

## Consequences

- One recommendation only, deterministic; no planner and no model call.
- The usefulness of the advice is unknown until reviewers and reviewed cases exist (owner-provided).
- The `/admin/intents` reading is exercised only through unit tests and the web tests, not against a running Guard
  with an uncertain intent.

## Reconsider when

- Reviewed cases show a measured benefit or a burden (expand or remove).
- A second situation is requested with its own acceptance tests.
- The Guard stream changes how intents or approvals are exposed.
