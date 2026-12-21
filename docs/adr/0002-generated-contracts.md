# ADR-0002: One contract source with generated language bindings

Status: existing R1 implementation choice, documented retrospectively.
Recorded: 27 September 2026; this record does not assert a new qualification run.

## Context

The native core and adapters in different languages must agree on portable values,
record shapes and encoding. Manually maintaining equivalent definitions allows
meaning and serialization to drift.

## Decision

Use [core.toml](../../contracts/schemas/core.toml) as the contract source and
[contractgen](../../tools/contractgen/src/main.rs) to generate Rust, TypeScript and
Python bindings. Retain handwritten canonical value/codec primitives and shared
vectors. Do not independently edit generated representations. Protocol changes need
explicit compatibility behavior and regenerated evidence in the affected languages.

## Consequences

Schema changes are coordinated within one repository. The generated-binding check
can detect stale outputs; codec vectors check actual representations. Additional
languages require their own generator/runtime evidence. Strict decoding means new
fields/variants cannot be assumed backwards compatible. Trial-oriented records need
versioned extensions for production context, not fake trial values.

## Evidence and reconsideration

[R1 cases](../../qualification/cases/r1.toml),
[contract vectors](../../crates/geo-contracts/tests/vectors.rs), and
[the ledger](../../qualification/status.toml). Revisit the schema/generator mechanism
only for a demonstrated representation or maintenance need, preserving canonical
semantics and explicit migration. The trust-layer additions remain pending work.
