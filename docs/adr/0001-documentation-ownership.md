# ADR-0001: Workspace system docs and repository implementation docs

Status: accepted by explicit user direction. Recorded: 27 September 2026.

## Context

The initial trust-layer update duplicated system documents in workspace and monorepo
docs. The user wants general docs/system plans at workspace level and the repository
to follow the other repos' Explanation, Deferred and ADR pattern.

## Decision

Workspace `docs/` owns product direction, system architecture, delivery plan,
capability targets, qualification requirements and shared references. Keep one copy.
Monorepo `docs/` owns implementation explanations, local ADRs and deferred work.
Local documents link to workspace requirements and actual code/tests.

`qualification/status.toml` remains the authoritative machine-checked gate ledger.
Deferred entries explain limitations, rationale and revisit triggers; they neither
replace qualification gaps nor create a second system roadmap. Repository instructions
and both documentation indexes describe this division.

## Consequences

System edits no longer need synchronization. A standalone product clone includes
implementation docs and evidence but may lack the workspace links; obtain those
requirements before changing system scope. Builds/tests do not require workspace
docs or donor checkouts. If documentation later needs independent publication, choose
an explicit publishing/versioning mechanism rather than restoring manual mirrors.

## References and reconsideration

[Workspace index](../../../docs/README.md), [local index](../README.md),
[repository instructions](../../AGENTS.md). Revisit distribution of the docs if a
standalone contributor or release process needs versioned system requirements;
preserve single ownership when doing so.
