# ADR-0003: SQLite metadata and durable content-addressed evidence

Status: existing R1 implementation choice, documented retrospectively.
Recorded: 27 September 2026; no new storage qualification is implied.

## Context

A local campaign must retain useful evidence after interruption. Publishing a final
metadata record before its artifact is durable can leave a finding with missing
supporting data. A hosted database should not be required for the local workflow.

## Decision

[geo-artifacts](../../crates/geo-artifacts/src/lib.rs) uses SQLite for lifecycle
metadata/references and immutable content-addressed files for evidence. Write and
sync a temporary object, verify its digest, rename/sync it into place, then commit
its metadata reference. Reconcile partial/orphaned/missing/corrupt objects after
interruption rather than silently treating them as valid completed evidence.

## Consequences

Storage has an explicit crash/recovery contract and no required server database.
Metadata and files need coordinated retention. Process-abort tests on APFS do not
establish power-loss behavior on all filesystems. Mutable lifecycle events and object
hashes do not constitute a tamper-evident production ledger; signed checkpoints and
external anchors are separate future work.

## Evidence and reconsideration

[Crash tests](../../crates/geo-artifacts/tests/crash.rs),
[R1 evidence requirements](../../qualification/cases/r1.toml). Revisit the backend
when measured workload or remote/multi-tenant requirements justify it, preserving
publication integrity, explicit corruption outcomes and migration semantics.
