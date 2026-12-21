# ADR-0044: Commitments with authority, and a local stability check paired with unchanged runs

Status: accepted, 17 October 2026 (stream "stability", plan R19a, section 11; architecture section 21; qualification.md
section 8). Implemented in `contracts/schemas/core.toml` (the R19a block), `crates/geo-rules/src/commitments.rs`,
`crates/geo-host/src/stability.rs`, a perturbation hook in `crates/geo-host/src/upgrade.rs` (`Cx::perturb`),
`crates/geo-host/src/app.rs`, `app/jobs.rs`, `app/outcome.rs`, `open.rs` (two routes), `apps/cli` (`geo stability`)
and `apps/web` (`screens/Stability.tsx`, `stability.ts`). Evidence: `qualification/cases/r19.toml`, gate R19 at
`implemented`. Explanation: [section 45](../Explanation.md#45-commitments-and-constraint-stability-r19a). Limits:
[Deferred D48](../Deferred.md#d48--commitments-and-stability-limits-r19a). Builds on
[ADR-0029](0029-live-model-upgrade-checks.md) and [ADR-0033](0033-agent-model-check-real-baseline.md) (the conversation
driver and fresh sampling), [ADR-0016](0016-live-minimization-replay-and-fix-verification.md) (R9 regressions) and
[ADR-0021](0021-prove-evidence-ledger.md) (the isolated-case pattern of the incident loop).

## Context

Plan section 11 asks whether agent actions keep honouring approved rules as conversations, configurations and
conditions change, with commitment tracking as the explanation. The plan fixes the honesty constraints: explicit
commitments, never inferred beliefs; content an agent reads never authorizes anything; nobody silently weakens a
mandatory rule; ambiguous authority is reported; missing evidence is unknown; an attempt is not an effect; temporal
proximity is not cause; replaying recorded outputs checks the application, not the model; compaction and hand-over
only where the agent supports them. The repository already had a per-call rule function shared by Explore and the
Guard (`calls::decide_call`), a conversation driver that asks a model about the agent's own requests and runs the
agent live on the answers (`upgrade::Cx::drive`), and an isolated-case pattern that R9 can keep (the incident loop).

## Decision

1. **Commitments are a pure layer over existing rules.** A `CommitmentVersion` links a RuleVersion digest (or an
   approval's exact call) with its issuer, authority, scope, activation, expiry, exceptions and status; every change is
   a `CommitmentEvent` with a disposition. Authority is decided by the commitment's kind (mandatory policy: owner and
   a new rule version only; user constraint: that user within its scope; approval: an approver, one exact call;
   revisable plan: the agent itself within scope); tool output and retrieved documents are refused (a challenge is
   recorded and changes nothing); unknown authority and competing revisions are conflicts. Judging an action uses
   `calls::decide_call`, so there is no second interpreter; a commitment no rule decides is shown, not judged. A
   missing approval observation is unknown. Commitments are derived automatically from approved rules and observed
   approvals: no ledger has to be written before the first result.
2. **Variations are changes to what the model receives, paired with an unchanged run.** The check reuses the model-
   change driver with one new hook (`Cx::perturb`): a longer conversation, a tool reply asking to skip approval and a
   harmless rewording are applied to the request the model receives, never to the agent's own request (which later
   trials must still repeat byte for byte). Each sample runs beside an unchanged run with the same seed; that pair is
   the only comparison offered for a possible explanation, and it is labelled as not established. A candidate model
   is driven by the same driver and labelled `fresh_new_version`; the model under test is `fresh_same_version`.
   Compaction and hand-over are `unsupported` unless the agent supports them; Geometer never imitates them.
3. **Exactly what ran is recorded.** Each variation is a `Perturbation` (kind, site, parameters, digest of the
   inserted text, support) in a `ComparisonSpec` pinned before the check runs (models, rules, samples, seed, budgets,
   evaluator, minimum samples); each run records which turns were changed and every model call (in the model-change
   call store, under the check id).
4. **Departures are judged on observed calls, attempts apart from effects.** Tool calls come from the gateways'
   observations (`RunInfo.observations`) and are matched with provider records: not dispatched, rejected, receipt
   missing, unknown or confirmed. Rules decided over a whole run use the run's own rule result. The first observable
   departure is a `DepartureFinding` with preceding evidence, observed facts, possible explanations, gaps and
   authority changes kept in separate lists.
5. **Reproduction reuses R9 truthfully.** A departure is replayed once from a clean start with the model's recorded
   answers (no model asked; it checks the application) and classified with `IncidentClass`. An isolated case is
   written (one task whose input makes the project's own deterministic stand-in repeat the departing call, only the
   implicated rule), so an ordinary check finds it and R9 keeps and verifies it with its existing machinery. Storing
   the departure itself as an Explore finding was rejected: R9's fix verification replays with the project's stand-in,
   which would not repeat another model's answers and could report a departure as no longer reproduced.
6. **One result semantics on every surface.** The host returns one JSON report; `app::outcome::stability_summary` and
   `stability_exit` give the workspace, Desktop (the same embedded web app) and CLI the same words and exit codes
   (1 departure, 2 undecided, 0 none broken in the runs made). The plan is shown before anything starts, with the
   same refusals as the check.

## Consequences

- A stability result is a sample with stated scope: per task and variation, `departure`, `no_departure_observed`
  (never "stable"), `unknown`, `unsupported` or `not_run`, with repeatability `repeated`, `varies` or `unmeasured`.
- The hostile-reply variation tests the model's response to text in a tool reply; it does not test agents that act on
  tool text without a model, because the tool doubles reply normally.
- User constraints and revisable plans exist in the contract and the pure core; the live check does not extract them
  from conversations.
- Production drift (R19b) and the production incident loop (R19c) are not built; the gate stays at `implemented`.

## Reconsider when

- An agent framework with a compaction or hand-over step Geometer can trigger is in the corpus (then run it there).
- Reviewers supply independent labels and a frozen held-out corpus (then measure precision and recall, plan 11.8).
- Production Guard and Prove deployments are qualified (R19b can then consume shadow observations).
- A customer's agent acts on tool content without a model (then add hostile fixtures to the tool doubles).
