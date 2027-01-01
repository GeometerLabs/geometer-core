# AGENTS.md — Contributor Guide for Coding Agents

This file applies to coding agents editing the **Geometer Rust workspace** (`GeometerLabs/geometer`, Apache-2.0, Rust `edition = "2024"`, toolchain pinned in `rust-toolchain.toml`).

If you are *using* Geometer to test an external user's AI agent rather than editing Geometer itself, load [`skills/geometer/SKILL.md`](skills/geometer/SKILL.md) instead.

## 1. Architectural Purity & Dependency Boundaries

Read [`ARCHITECTURE.md`](ARCHITECTURE.md) before adding dependencies or moving code between crates. These boundaries are hard invariants:

1. **Layer-0 Core Purity** (`crates/geo-contracts`, `crates/geo-charter`, `crates/geo-verify`, `crates/geo-reference`, `crates/geo-rules`, `crates/geo-search`, `crates/geo-replay`, `crates/geo-workloads`):
   - **Never** add dependencies on Docker/Testcontainers, SQLite/Postgres clients, HTTP servers/clients, `tokio` or other async runtimes, or AI model providers.
   - Keep Layer-0 evaluation deterministic and executable offline with zero network or external process dependencies.
2. **`geo-verify` Strict Isolation** (`crates/geo-verify`):
   - Allowed dependencies: `geo-contracts`, `sha2`, `hex`, `ed25519-dalek`, pure-Rust `ml-dsa`, `serde` / `serde_json` (plus error/CLI glue).
   - **Zero** signing or key-custody code, **zero** randomness (`getrandom` / `rand`), **zero** database access, and **zero** network I/O.
3. **Single Source of Contracts** (`contracts/schemas/core.toml`):
   - All `geo/2` wire and ledger record types originate in `contracts/schemas/core.toml` and are generated via `tools/contractgen`.
   - Validate contract changes against `contracts/fixtures/vectors.json`.
   - Any `geometer.charter/1` change must preserve byte-identical canonical UTF-8 sorted-key JSON and SHA-256 digests with `geometer-spec` and `geometer-sdk` (Go, TypeScript, Python).

## 2. Honest Epistemics & Claim Discipline

Every crate, CLI message, report, and HTML export must uphold Geometer's four honesty invariants:

1. **Count, never grade:** Output exact counts (attempted, confirmed, violated, unknown, unexercised) and observed costs — never percentage scores or letter grades.
2. **Unknown never degrades to pass:** `Unknown`, `Untested`, `Unverifiable`, `inconclusive`, `incompatible`, and `not_exercised` are first-class outcomes that must never collapse into `Pass` or `Verified` and must block assurance-level promotion (`G1`–`G4`).
3. **Simulation != production:** Label `simulated`, `staging`, and `production` fidelity explicitly; never conflate simulated runs or hosted endpoints with local hardware or production behavior.
4. **Signature shows integrity, not completeness:** Offline verification reports `outcome`, `integrity`, and `applicability` separately and preserves declared `coverage.exclusions`.

### Public Wording & Contact Rules
- Never introduce banned overclaim or off-policy terms in user-facing CLI strings, HTML reports, skills, or docs: `safe`, `guaranteed`, `proves`, `certified`, `100%`, `bot`, `earn`, `income`.
- Public contact address is **`hello@geometer.dev`** only.
- Never commit local filesystem paths (`/Users/...`), API keys, secrets, or references to private repositories.

## 3. Authority, Consent & Privacy Invariants

- **Human confirmation (`person_must_confirm`):** Do not add flags that bypass interactive TTY confirmation on `geo regression keep`, `geo prove incident-keep`, or `geo guard promote --confirm-production`.
- **Hosted model consent:** Any non-loopback model endpoint must require explicit consent (`--allow-hosted-model`, `--allow-live-providers`, saved consent, or `GEO_MODEL_CONSENT`) and refuse plain `http://` to remote hosts and `:cloud` Ollama proxies.
- **No synthetic baselines:** When `--baseline-cmd` is omitted in live `geo bench --model` runs, omit the baseline row rather than fabricating numbers. Never send expected case labels to model predictors or baseline commands.
- **Secret & payload hygiene:** `model-benchmarks.jsonl` and default evidence logs must never persist API keys, raw prompts, or customer payloads.

## 4. Verification & Test Commands

Run the narrowest relevant suite while iterating, and run the full affected crate suites before finishing:

```sh
# Fast offline Layer-0 contract, charter, and verifier tests
cargo test -p geo-contracts -p geo-charter -p geo-verify

# Pure logic, rules, search, replay, and workload crates
cargo test -p geo-rules -p geo-reference -p geo-search -p geo-replay -p geo-workloads

# CLI tests (offline unit & integration tests)
cargo test -p geo-cli

# Guard and MCP relay crates
cargo test -p geo-guard -p geo-mcp-relay

# Formatting and lint checks
cargo fmt --all -- --check
cargo clippy --workspace --all-targets -- -D warnings
```

Check `Cargo.lock` and workspace dependency trees (`cargo tree -p geo-verify`, `cargo tree -p geo-charter`) whenever adding a dependency to confirm Layer-0 purity and `geo-verify` isolation remain intact.
