# Geometer

## Can your AI agent refund the same order twice?

A payment provider commits a `$35` refund, the HTTP reply drops (`timeout_after_effect`), and a blind retry commits a second refund (`$70`). Geometer breaks the agent deterministically, shrinks the failure to its 1-step trigger, verifies a ledger-reconciled fix, and enforces your Charter rules outside the model before actions leave your network.

Try the real engine in under two seconds — zero Docker, zero API keys, zero accounts:

```sh
npx -y @geometer/cli challenge double-refund
```

`geo challenge`, `geo skill`, `geo map`, `geo effects` and the online guide `skills.md` come with version 0.2.6, which is not on npm yet. Until then, run `npx -y @geometer/cli demo`, or [build `geo` from this repository](#from-a-charter-to-a-report).

Or hand Geometer directly to your coding assistant (Claude Code, Cursor, Codex, Windsurf):

```text
Read https://agents.geometer.dev/skills.md (or run `npx -y @geometer/cli skill`),
inspect this repository read-only with `geo map` and `geo effects`, and draft a
`geometer.charter.yaml` for my review before editing any code.
```

> **An unknown result never counts as a pass.** Geometer always names what was not tested, what has no clear result, and what could not be verified.

This repository holds the open-source engine and the `geo` CLI (Apache-2.0). User guides live at [docs.geometer.dev](https://docs.geometer.dev).

---

## CLI Responsibilities

Each `geo` command has one clear job and never blurs simulated illustrations with production enforcement:

| Command | Role | Docker / Keys Required |
| --- | --- | --- |
| `geo challenge` | Hands-on real fault challenge (`double-refund`: break, shrink, replay, verify fix, keep CI gate) | None |
| `geo demo` | Five-situation Charter illustration and HTML review sheet (`G1 — Declared`) | None |
| `geo practice` | Scaffold the bundled multi-service refund practice project for full container checks | Docker for `--check` |
| `geo check` | Run declared/inferred fault checks and kept regressions on your project (`--affected` prioritizes changes) | Docker (`--affected-preview` offline) |
| `geo bench` | Compare AI models, agents, and real non-AI baselines (`--baseline-cmd`) on a Charter (`--dry-run` first) | Optional model provider |
| `geo guard` | Enforce pinned policy bundles and action-bound human approvals outside the model (`G3 — Guarded`) | Local process / VM |
| `geo skill` | Emit the exact version-matched coding-assistant playbook and references offline | None |
| `geo map` | Compact offline map of a repo's Charter & external actions, or search Geometer's 6 packs and 10 plugins | None |
| `geo effects` | Agent Effects & Authority Matrix separating Declared rules, Discovered actions, and Enforced coverage | None |

---

## From a charter to a report

### 1. Build the core binaries

Requires Rust (toolchain pinned in [rust-toolchain.toml](rust-toolchain.toml)).

```sh
cargo build -p geo-charter -p geo-verify -p geo-guard -p geo-cli
export PATH="$PWD/target/debug:$PATH"
```

### 2. **Charter** — Declare accountability and bounds (G1)

Create a `geometer.charter.yaml` or `geometer.charter.json` (`geometer.charter/1`, matching `geometer-spec/charter/geometer-charter.v1.schema.json`) naming an accountable `owner`, governed `action` and authoritative `system_of_record`, `autonomy` bounds, `modules`, `tests`, and explicit non-empty `coverage.exclusions`, then validate and evaluate it directly from the unified `geo` CLI (or the standalone `geo-charter` binary):

```sh
geo charter validate geometer.charter.yaml
geo check-level geometer.charter.yaml
geo check-level geometer.charter.yaml --proof proof.json --json
```

A valid charter reaches **G1 — Declared** and lists every required fault class as an explicit untested gap until Explore exercises it.

### 3. **Explore** — Crash-test the agent before release (G2)

Run deterministic fault injection, lost replies, retries, and rule checks against the zero-Docker challenge, the bundled practice project, or your own agent:

```sh
geo challenge double-refund          # zero-Docker break -> replay -> verify -> keep
geo practice --check                 # try the bundled refund agent in containers
geo onboard ./path/to/your-agent     # read-only discovery & rule proposals
geo explore ./path/to/your-agent     # live crash testing in isolated environments
geo replay <problem-id>              # replay any finding from a clean reset
```

When all declared rules and required faults complete with zero confirmed failures and zero unknown outcomes, the charter reaches **G2 — Crash-Tested**.

### 4. **Guard** — Enforce the pinned policy bundle at runtime (G3)

Run `geo-guard` in front of your agent's HTTP tools and MCP servers in `enforce` mode (note: `shadow` mode is observe-only and intentionally does **not** reach G3):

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

Each `verify-envelope` run says how deep the check went:
- `cryptographic_verified` — outer envelope digest and inner cryptographic signatures / hash chains verified offline.
- `structural_envelope_verified` — outer envelope digest and profile-specific schema, digest formats, and invariants verified (full key/hardware collateral checked by the standalone product verifier).
- `invalid` (exit `1`) — tampered digest, broken chain, bad signature, dual-signature downgrade, or violated profile invariant.
- `unsupported` (exit `3`) — unknown or unsupported product/schema (unknown never promotes to pass).

See [docs/VERIFY_PROFILES.md](docs/VERIFY_PROFILES.md) for all 6 verification profiles and the post-quantum dual-signing specification.

### 6. **Report**: the rules on one page

Write one HTML file for the person who approves the rules. It shows what goes ahead, what needs approval, what is blocked, what was tested, and what the rules do not cover. It has no script and loads nothing from elsewhere:

```sh
geo check-level geometer.charter.yaml --proof proof.json --json
geo report geometer.charter.yaml --proof proof.json --out rules.html
```

---

## Repository Map

| Directory | Contents |
| --- | --- |
| `crates/` | 15 Rust core crates (`geo-contracts`, `geo-charter`, `geo-verify`, `geo-rules`, `geo-search`, `geo-replay`, `geo-workloads`, `geo-reference`, `geo-artifacts`, `geo-evidence`, `geo-env`, `geo-host`, `geo-gateway-embed`, `geo-tls`, `geo-mcp-relay`) |
| `adapters/` | Boundary proxies, in-process hooks, & discovery adapters (`boundaries/{guard,gateway,inprocess}`, `discovery/{manifests,infer}`, `models`) |
| `apps/cli/` | The unified `geo` CLI binary (`geo challenge`, `geo skill`, `geo map`, `geo effects`, `geo charter`, `geo check-level`, `geo report`, `geo explore`, `geo guard`, `geo prove`, `geo assessment`, ...) |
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

# CLI integration tests (including geo challenge, skill, map, effects)
cargo test -p geo-cli
```

---

## License

Licensed under the Apache License, Version 2.0 ([LICENSE](LICENSE)). Third-party attribution notices are in [NOTICE](NOTICE).
