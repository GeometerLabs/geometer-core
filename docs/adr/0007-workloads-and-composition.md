# ADR-0007: Workloads as one ActionGraph, classified by effects, composed by entity type

Status: accepted, 27 September 2026. Implemented in R5 slices 1–4; evidence in the
[R5 cases](../../qualification/cases/r5.toml).

## Context

R5 needs workloads from very different sources (existing tests, API schemas, source
routes, agent tasks, supplied conversations, interactive sessions) to run against the same
environments and to be composed so different workflows touch the same entities. Two
failure modes had to be designed out: calling a 2xx response a write (asynchronous and
idempotent endpoints are common), and composing workflows by parameter name (every `:id`
bound to one entity).

## Decision

- **One graph.** Every importer produces a `WorkloadRecipe` around the existing
  `ActionGraph`. The R5 fields are additive options (source, expectation, completion,
  workflow, retry, actor authority), so R4-era graphs decode unchanged. Executable
  operations are named `<service>:<METHOD> <path>` (HTTP), `<service>:<command>`
  (process) or `approve:<tool>.<operation>`.
- **Outcomes from effects.** A node is classified from store statements attributed to it
  (committed, unchanged or rolled back), provider receipts and completion observations
  (`geo_workloads::classify`), never from the response status alone. An acknowledgment is
  asynchronous only when its declared completion is observed; lost observations, missing
  attribution or unobserved stores make the outcome unknown rather than a read.
- **Attribution.** Where the application carries the node id to its store
  (`/*geo:action=...*/`, `<id>/deferred` for work done later), statements are attributed
  exactly and contention between workflows can be claimed. Without it, statements are
  attributed only by the node's distinctive input values and contention is not claimed.
- **Contention is strict.** Two committed transactions of different workflows and actors,
  overlapping from BEGIN to COMMIT in the gateway's order, with equality footprints that
  agree on a shared column. Inserts (unknown footprints) are only "possible". The
  Postgres gateway therefore observes BEGIN.
- **Composition by entity type.** Slots are typed (`entity:order`). Links are explicit:
  a consumer takes the nearest earlier producer's typed output, consumers without a
  producer share a slot, and a part with two slots of one kind is not collapsed.
  Credentials (`cred/...`) are global and resolved at run time, never stored in a recipe.
- **Concurrency without schedule control.** HTTP nodes of a wave leave one driver process
  together (a barrier); process nodes run beside them one at a time so receipts can be
  attributed. Contention is sought with bounded repeats, and the attempts are reported.
- **Conversations drive the stand-in.** A supplied conversation's assistant turns are
  loaded as a script into the scripted model; variants with substituted values are
  labelled as such, never as model behaviour.
- **Sessions are promoted explicitly.** Commands are recorded by the shell
  (PROMPT_COMMAND), the sandbox workspace is frozen as the recipe's revision, and replay
  runs in fresh sandboxes. Uncaptured manual input or a used credential blocks the replay
  claim.

## Consequences

- A generic schema/route/task/session path exists without an agent framework or SQL
  model; agent tasks are one source among several.
- Real contention is demonstrated only where the application carries node ids; the
  independent voting app shows asynchronous completion but no attributable contention.
- Timing is uncontrolled: contention may need repeats and is not guaranteed per attempt.
  Choosing interleavings is R6.
- Route analysis is heuristic source reading (Likely facts); what it cannot resolve is a
  named gap, not a guess.

## Reconsider when

R6 adds schedule control (repeats become unnecessary); an adapter protocol replaces the
in-process executor; a standard carrier (W3C trace context propagated to SQL) is widely
available in target applications.
