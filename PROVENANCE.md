# Provenance

This repository (`geometer`) is the clean Apache-2.0 open-core extraction of the Geometer assurance engine, offline verifiers, adapters, and unified CLI.

## Source Commits

| Source Repository | Commit | What Was Extracted / Referenced |
| --- | --- | --- |
| `monorepo` | `f72dd9eca3a9` | Core Rust workspace (`crates/geo-*` 14 crates, `adapters/boundaries/{guard,gateway,inprocess}`, `adapters/discovery/{manifests,infer}`, `adapters/models`, `apps/cli`, `contracts/{schemas,fixtures}`, `recipes/`, `tools/{contractgen,geo-qual,zig-cc-musl.sh}`, `Cargo.lock`, `toolchains.lock`, `rust-toolchain.toml`, `rustfmt.toml`, `.cargo/config.toml`), qualification corpus & evidence (`qualification/` including `cases/`, `corpus/`, `status.toml`, `evidence/`, `applications/`, `challenges/`, `perf/`, `probes/`, `r12/`; excluding 4 MiB preallocated `reserve` disk-guard files and any `.tar`/build caches), donor provenance (`provenance/donors.json`, `provenance/ports/`), and core documentation (`docs/Explanation.md`, `docs/Deferred.md`, `docs/release-runbook.md`, `docs/adr/`, `docs/user/`). Enterprise-only apps (`apps/fleet`, `apps/licence`, `apps/model-gateway`) and export scripts (`tools/release/export_open.py`) were intentionally excluded. |
| `geometer-verify` | `a73b366ca30d` | Apache-2.0 `LICENSE`, third-party attribution `NOTICE` baseline, and cross-product `geometer.envelope/1` profile reference. |
| `quantum` | `b4ed9e7984` | Post-quantum dual-signing (`Ed25519 + ML-DSA-65`, FIPS 204 ML-DSA-65), domain-separated digesting (`quantum:v1:`), anti-downgrade rules for `AlgorithmSuiteDual`, and bundle path-hygiene specification documented in `docs/VERIFY_PROFILES.md`. |

## New Open-Core Additions

- `crates/geo-charter`: Native Apache-2.0 Rust library and `geo-charter` CLI implementing `geometer.charter/1` validation, G1–G4 assurance ladder evaluation (with strict unknown-never-promotes-to-pass semantics), and printable 1-page executive review HTML generation using zero external dependencies beyond existing workspace crates.
- `docs/VERIFY_PROFILES.md`: Unified 6-profile verification routing (`core`, `commerce`, `markets`, `memory`, `privacy`, `quantum`) and `Ed25519 + ML-DSA-65` dual-signing specification.
- `README.md`, `ARCHITECTURE.md`, `contracts/README.md`, `NOTICE`, `PROVENANCE.md`.
