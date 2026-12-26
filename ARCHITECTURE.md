# Geometer Architecture & Crate Dependency Rules

Geometer is structured as a single Apache-2.0 Rust workspace with strict dependency-direction boundaries so that **verification**, **contract codecs**, **charter evaluation**, **rule semantics**, and **search/replay algorithms** remain independent of container runtimes, databases, network stacks, and model providers.

---

## 1. Layered Crate Map

### Layer 0 — Pure Contracts, Semantics & Verification (No Runtime / No DB / No Network)

| Crate | Path | Responsibility |
| --- | --- | --- |
| `geo-contracts` | `crates/geo-contracts` | Canonical encoding, portable values, generated contract records (`contracts/schemas/core.toml`), framing, and protocol session guard. Zero runtime/DB/model dependencies. |
| `geo-charter` | `crates/geo-charter` | `geometer.charter/1` schema validation (including optional ADR-0072 leases, freshness, Simplex fallback, hardware approval, and revocation categories), G1–G4 assurance ladder evaluation (unknown never promotes to pass), and self-contained printable executive review HTML generation. |
| `geo-verify` | `crates/geo-verify` | Standalone offline verifier (`geo-verify`) for evidence packs, assessment certificates, `geometer.envelope/1` inspection/wrapping (including optional three-stage `decision_stages` and hardware approval verification), and Ed25519 / FIPS 204 ML-DSA-65 signature verification. |
| `geo-reference` | `crates/geo-reference` | Finite actor/state models, exhaustive scheduler, and history interpreter used as independent comparison targets. |
| `geo-rules` | `crates/geo-rules` | Typed rule evaluation over observations and observer state with explicit `unknown` and `unexercised` outcomes, plus the portable zero-I/O `primitives::AuthorityKernel` (multi-dimensional leases & vector budgets, freshness watchdogs, wire-level provenance pinning, bounded sequence monitors, Simplex fallback routing, category circuit breakers, WebAuthn/Ed25519 challenge binding, three-stage `StageReceipt`, and canonical JSON FFI/WASM boundary `eval_canonical_json`). |
| `geo-workloads` | `crates/geo-workloads` | Typed `ActionGraph` import (tests, schemas, routes, tasks), workload composition, and contention evidence. |
| `geo-search` | `crates/geo-search` | Controlled exploration core: offers/permits, settlement ledger, conservative dependence, partial-order-reduced search. |
| `geo-replay` | `crates/geo-replay` | Finding witness minimization, portable replay recipes, fix verification, and model-upgrade reports (behind an abstract `Runner`). |

### Layer 1 — Storage, Cryptography, Sandboxing & Relays

| Crate | Path | Responsibility |
| --- | --- | --- |
| `geo-artifacts` | `crates/geo-artifacts` | Durable campaign store (SQLite metadata + immutable content-addressed artifact files). |
| `geo-evidence` | `crates/geo-evidence` | Append-only per-tenant evidence ledger, hash links, key log with rotation/revocation, Ed25519 & ML-DSA-65 signing, at-rest payload encryption (`XChaCha20-Poly1305`), and pack export. |
| `geo-tls` | `crates/geo-tls` | Per-environment ephemeral test CA and leaf certificates for TLS tool endpoints. |
| `geo-gateway-embed` | `crates/geo-gateway-embed` | Build-time embedding of the static Linux musl `geo-gateway` binary placed inside sandboxes. |
| `geo-env` | `crates/geo-env` | Environment planning (Compose/config discovery), Testcontainers-backed provisioning, and verified reset barriers. |
| `geo-mcp-relay` | `crates/geo-mcp-relay` | Line-delimited JSON-RPC relay for MCP (stdio ↔ child process and stdio ↔ Streamable HTTP). |
| `geo-host` | `crates/geo-host` | Local host engine orchestrating discovery, sandbox sessions, exploration, replay, Guard integration, and durable state behind `geo`. |

### Layer 2 — Adapters

| Crate | Path | Responsibility |
| --- | --- | --- |
| `geo-discover` | `adapters/discovery/manifests` | Read-only manifest discovery building a `ProjectGraph` without executing repository code. |
| `geo-infer` | `adapters/discovery/infer` | Static onboarding inference (services, MCP servers, candidate rules). |
| `geo-gateway` | `adapters/boundaries/gateway` | Static Linux musl in-sandbox protocol gateway decoding service traffic into typed observations. |
| `geo-guard` | `adapters/boundaries/guard` | Deployable Guard runtime: authenticating HTTP tool proxy & MCP gateway enforcing immutable policy bundles and optional `[primitives]` (`AuthorityKernel` leases, freshness, provenance, sequence monitors, Simplex fallbacks, category circuit breakers, and call-bound hardware approvals) in `shadow` or `enforce` mode with durable intent/approval ledgers. |
| `geo-models` | `adapters/models` | Optional proposal-assistance model boundary (deterministic stand-in, local Ollama, explicit-consent OpenAI-compatible HTTPS endpoints). |

### Layer 3 — Applications & Tools

| Crate | Path | Responsibility |
| --- | --- | --- |
| `geo-cli` (`geo`) | `apps/cli` | Unified developer CLI (`onboard`, `explore`, `check`, `replay`, `verify`, `charter`, `lease`, `kernel`, `mcp`, `status`, `ci`, `doctor`, `gc`). |
| `contractgen` | `tools/contractgen` | Generates canonical contract codecs from `contracts/schemas/core.toml`. |
| `geo-qual` | `tools/geo-qual` | Qualification runner and freshness/evidence gate checker. |

---

## 2. Dependency Rules

```mermaid
flowchart TD
  CLI["apps/cli (geo)"] --> Host["crates/geo-host"]
  CLI --> Rules["crates/geo-rules"]
  CLI --> Charter["crates/geo-charter (geo-charter)"]
  Host --> Env["crates/geo-env"]
  Host --> Search["crates/geo-search / geo-replay / geo-workloads"]
  Host --> Evidence["crates/geo-evidence"]
  Host --> Models["adapters/models"]
  Guard["adapters/boundaries/guard (geo-guard)"] --> Evidence
  Guard --> Verify["crates/geo-verify"]
  Guard --> Rules["crates/geo-rules"]
  Guard --> Relay["crates/geo-mcp-relay"]
  Evidence --> Verify
  Verify --> Contracts["crates/geo-contracts"]
  Search --> Contracts
  Rules --> Contracts
  Charter["crates/geo-charter (geo-charter)"]
```

1. **Core Purity**: `geo-contracts`, `geo-charter`, `geo-verify`, `geo-reference`, `geo-rules`, `geo-search`, and `geo-replay` must **never** depend on Docker/Testcontainers, SQLite/Postgres clients, HTTP servers, async runtimes (`tokio`), or model providers.
2. **Verifier Isolation**: `geo-verify` depends only on `geo-contracts`, hashing/crypto verification primitives (`sha2`, `hex`, `ed25519-dalek`, pure-Rust `ml-dsa`), and `serde_json`. It has zero signing/key-custody code, zero randomness, zero database code, and zero network access.
3. **Single Source of Contracts**: All wire and ledger record types originate in `contracts/schemas/core.toml` and are validated against `contracts/fixtures/vectors.json`.
4. **Honest Epistemics**: `geo-rules`, `geo-verify`, and `geo-charter` treat `Unknown`, `Untested`, and `Unverifiable` as first-class outcomes that never degrade into `Pass` or `Verified`.
