# Geometer

**The Apache-2.0 open-core assurance engine and CLI for AI agents that take real-world actions.**

Geometer connects the **charter** you declare before deployment, the **crash tests** you run before release, the **Guard** that enforces rules at runtime, and the **offline cryptographic proofs** any auditor can verify without trusting the runtime.

> **Core epistemic rule:** *Unknown never promotes to Pass.* Untested rules, inconclusive observations, shadow-only guards, and unverified evidence packs are always surfaced explicitly — never silently upgraded to green.

---

## 60-Second Quickstart: Charter → Explore → Guard → Verify → Report

### 1. Build the core binaries

Requires Rust (toolchain pinned in [rust-toolchain.toml](rust-toolchain.toml)).

```sh
cargo build -p geo-charter -p geo-verify -p geo-guard -p geo-cli
export PATH="$PWD/target/debug:$PATH"
```

### 2. **Charter** — Declare accountability and bounds (G1)

Create a `geometer.yaml` or `geometer.json` (`geometer.charter/1`, matching `geometer-spec/charter/geometer-charter.v1.schema.json`) naming an accountable `owner`, governed `action` and authoritative `system_of_record`, `autonomy` bounds, `modules`, `tests`, and explicit `coverage.exclusions`, then validate and evaluate it directly from the unified `geo` CLI (or the standalone `geo-charter` binary):

```sh
geo charter validate geometer.yaml
geo check-level geometer.yaml
geo check-level geometer.yaml --proof proof.json --json
```

A valid charter earns **G1 — Declared** and lists every required fault class as an explicit untested gap until Explore proves it.

### 3. **Explore** — Crash-test the agent before release (G2)

Run deterministic fault injection, lost replies, retries, and rule checks against a bundled sample or your own project:

```sh
geo practice --check                 # try the bundled refund agent
geo onboard ./path/to/your-agent     # read-only discovery & rule proposals
geo explore ./path/to/your-agent     # live crash testing in sandboxes
geo replay <problem-id>              # replay any finding from a clean reset
```

When all declared rules return `pass` with zero confirmed failures, the charter earns **G2 — Crash-Tested**.

### 4. **Guard** — Enforce the pinned policy bundle at runtime (G3)

Run `geo-guard` in front of your agent's HTTP tools and MCP servers in `enforce` mode (note: `shadow` mode is observe-only and intentionally does **not** earn G3):

```sh
geo-guard --help
```

### 5. **Verify** — Check signed evidence packs & 6-profile envelopes offline (G4)

Verify exported evidence packs, assessment certificates, and cross-product `geometer.envelope/1` artifacts with zero network or database access — supporting all **6 verification profiles** (`core`/`agents`, `commerce`, `markets`, `memory`/`geometerdb`, `privacy`/`trust`, `quantum`) and both classical Ed25519 and post-quantum hybrid **Ed25519 + ML-DSA-65** signatures:

```sh
# Multi-profile offline verification across all 6 Geometer profiles
geo-verify verify-envelope ./artifact.envelope.json
geo-verify verify-envelope ./artifact.envelope.json --json

# Inspect and route any wrapped geometer.envelope/1 or unwrapped artifact
geo-verify inspect ./artifact.json --json

# Verify an evidence pack against a pinned anchor, requiring hybrid PQC signatures
geo-verify ./pack.json --anchor ./anchor.json --require-profile hybrid

# Verify a signed assessment certificate bundle against a trusted issuer key
geo-verify assessment ./assessment-bundle --trust-key ./issuer-key.json
```

Every `verify-envelope` run reports an explicit **verification depth** so honesty invariants are always upheld:
- `cryptographic_verified` — outer envelope digest and inner cryptographic signatures / hash chains verified offline.
- `structural_envelope_verified` — outer envelope digest and profile-specific schema, digest formats, and invariants verified (full key/hardware collateral checked by the standalone product verifier).
- `invalid` (exit `1`) — tampered digest, broken chain, bad signature, dual-signature downgrade, or violated profile invariant.
- `unsupported` (exit `3`) — unknown or unsupported product/schema (unknown never promotes to pass).

See [docs/VERIFY_PROFILES.md](docs/VERIFY_PROFILES.md) for all 6 verification profiles and the post-quantum dual-signing specification.

### 6. **Report** — Generate a 1-page printable executive review

Produce a self-contained HTML review (zero external CSS/JS/fonts) displaying the G1–G4 ladder, honesty warnings, untested gaps, autonomy partition, required faults, and explicit coverage exclusions directly via `geo` (or standalone `geo-charter`):

```sh
geo check-level geometer.yaml --proof proof.json --json
geo report geometer.yaml --proof proof.json --out executive-review.html
```

---

## Repository Map

| Directory | Contents |
| --- | --- |
| `crates/` | 15 Rust core crates (`geo-contracts`, `geo-charter`, `geo-verify`, `geo-rules`, `geo-search`, `geo-replay`, `geo-workloads`, `geo-reference`, `geo-artifacts`, `geo-evidence`, `geo-env`, `geo-host`, `geo-gateway-embed`, `geo-tls`, `geo-mcp-relay`) |
| `adapters/` | Boundary proxies, in-process hooks, & discovery adapters (`boundaries/{guard,gateway,inprocess}`, `discovery/{manifests,infer}`, `models`) |
| `apps/cli/` | The unified `geo` CLI binary (`geo charter`, `geo check-level`, `geo report`, `geo explore`, `geo guard`, `geo prove`, `geo assessment`, ...) |
| `contracts/` | Single-source contract schemas (`schemas/core.toml`) and shared test vectors (`fixtures/`) |
| `qualification/` | Qualification corpus, cases, challenges, evidence, and `status.toml` |
| `provenance/` | Donor attributions (`donors.json`) and port records (`ports/`) |
| `recipes/` | Service lifecycle and reset definitions |
| `tools/` | `contractgen`, `geo-qual`, and `zig-cc-musl.sh` |
| `docs/` | Verification profiles & PQC spec ([docs/VERIFY_PROFILES.md](docs/VERIFY_PROFILES.md)), ADRs (`adr/`), architecture deep-dives (`Explanation.md`, `Deferred.md`), user guides (`user/`), and `release-runbook.md` |

Read [ARCHITECTURE.md](ARCHITECTURE.md) for the crate dependency graph and purity rules, and [PROVENANCE.md](PROVENANCE.md) for exact source commits.

---

## Running Tests

```sh
# Fast offline core verification tests
cargo test -p geo-charter -p geo-contracts -p geo-verify

# Pure logic crates
cargo test -p geo-rules -p geo-reference -p geo-search -p geo-replay -p geo-workloads
```

---

## License

Licensed under the Apache License, Version 2.0 ([LICENSE](LICENSE)). Third-party attribution notices are in [NOTICE](NOTICE).
