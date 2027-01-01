## Summary

<!-- State the concrete problem or behavior change in 2–4 lines. Link the motivating issue if applicable. -->

Closes #

## Affected Layers

- [ ] Layer 0 pure crates (`geo-contracts`, `geo-charter`, `geo-verify`, `geo-reference`, `geo-rules`, `geo-search`, `geo-replay`, `geo-workloads`)
- [ ] Layer 1 host/storage/evidence/sandbox (`geo-artifacts`, `geo-evidence`, `geo-env`, `geo-host`, `geo-mcp-relay`, `geo-tls`)
- [ ] Layer 2 adapters (`geo-discover`, `geo-infer`, `geo-gateway`, `geo-guard`, `geo-models`)
- [ ] Layer 3 CLI / tools (`apps/cli`, `tools/contractgen`, `tools/geo-qual`)
- [ ] Contracts (`contracts/schemas/core.toml` / `contracts/fixtures/vectors.json`)
- [ ] Skills / templates / docs (`skills/`, `AGENTS.md`, `.github/`)

## Verification Evidence

<!-- Paste the exact commands run and observed pass/fail counts. Do not write "tests pass" without command evidence. -->

```sh
# Example:
# cargo test -p geo-charter -p geo-contracts -p geo-verify
# cargo fmt --all -- --check
```

## Review Checklist

- [ ] **Layer-0 purity & `geo-verify` isolation:** No runtime/DB/network/async/model dependencies added to Layer 0; `geo-verify` retains zero signing, randomness, DB, or network code (`ARCHITECTURE.md`).
- [ ] **Contract parity:** If wire/ledger/charter schemas changed, `contracts/schemas/core.toml` and `contracts/fixtures/vectors.json` were updated and canonical SHA-256 digests match.
- [ ] **Honest epistemics:** `unknown`, `inconclusive`, `incompatible`, and `not_exercised` outcomes never degrade into `pass` or `verified`.
- [ ] **Authority & consent boundaries:** No TTY/confirmation bypasses (`person_must_confirm`), no unconsented hosted model calls, no synthetic baseline rows.
- [ ] **Wording & hygiene:** Zero banned overclaim words (`safe`, `guaranteed`, `proves`, `certified`, `100%`, `bot`, `earn`, `income`), zero leaked secrets or local paths, public contact `hello@geometer.dev` only.
- [ ] **Human-reviewed diff:** Every changed line has been reviewed; no unrelated formatting churn or unverified boilerplate.

<!-- Reporting a security vulnerability? Close this PR and follow SECURITY.md / email hello@geometer.dev instead. -->
