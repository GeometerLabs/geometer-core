# Geometer Contracts

This directory is the single source of truth for Geometer's wire, ledger, and evidence record formats.

## Contents

- [`schemas/core.toml`](schemas/core.toml): Canonical contract schema definitions (record types, field order, canonical byte serialization rules, and `geo/2` protocol records).
- [`fixtures/vectors.json`](fixtures/vectors.json): Cross-language canonicalization and digest test vectors.
- [`fixtures/assessment/`](fixtures/assessment/): Assessment certificate and bundle test fixtures (unsigned and signed structures).
- [`fixtures/semantic/`](fixtures/semantic/): Semantic observation and rule evaluation fixtures.

## Regenerating and Checking Codecs

Rust contract types in `crates/geo-contracts` are generated from `schemas/core.toml` using `tools/contractgen`:

```sh
cargo run -p contractgen -- --check
```
