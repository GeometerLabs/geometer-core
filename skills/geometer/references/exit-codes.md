# Geometer CLI Exit Codes

Always pair exit codes with `--json` output when automating Geometer from a coding assistant or CI pipeline. Pay close attention to **`geo replay`**, whose exit `0` / `1` semantics are intentionally **inverted** relative to `geo check` and `geo verify`.

## 1. Critical Inversion Warning: `geo replay` vs `geo check` / `geo verify`

- In **`geo check`**, **`geo ci`**, **`geo explore`**, and **`geo verify`**:
  - `0` means **no rule violation** in the tested scope (for `geo verify`: `no_longer_reproduced`).
  - `1` means **confirmed violation** (for `geo verify`: `reproduced`, the failure still happens).
- In **`geo replay --adapter <cmd> --bundle <path>`**:
  - `0` means the recorded failure **WAS reproduced cleanly** (the bug occurred as recorded).
  - `1` means the recorded failure **was NOT reproduced** (a clean run — the bug did not occur).

Do **not** treat exit `0` from `geo replay --adapter --bundle` as "the fix works", and do **not** treat exit `1` from `geo replay --adapter --bundle` as "replay crashed". Check the JSON `reproduced`, `end`, and `divergence` fields.

## 2. Exact Command Exit-Code Table

| Command | Exit `0` | Exit `1` | Exit `2` | Exit `3` / Other |
| --- | --- | --- | --- | --- |
| `geo check` / `geo ci` | No violation in tested scope (check `not_tried` & exclusions) | Confirmed rule violation or reproduced kept check | Missing required evidence, nothing checkable, or inconclusive | `3`: infrastructure/Docker/runtime error; `130`: `SIGINT` |
| `geo explore` (sandbox or `--adapter`) | Clean across explored trials (`outcome: "clean"`) | Confirmed rule violation (`outcome: "violated"`) | Incomplete, budget exhausted before required proof, invalid/conformance failure (`outcome: "incomplete"`) | `3`: infrastructure or usage error |
| `geo verify <finding>` | `no_longer_reproduced` (fixed within tried runs & nearby cases) | `reproduced` (problem still occurs) | `inconclusive` or `incompatible` (never treat as fixed) | `3`: infrastructure/runtime error |
| `geo regression run` | All kept checks held (none reproduced) | At least one kept check reproduced a violation | At least one kept check was `inconclusive` or `incompatible` | `3`: infrastructure/runtime error |
| **`geo replay --adapter <cmd> --bundle <file>`** | **Failure IS reproduced cleanly** (`reproduced: true`) | **Failure NOT reproduced** (`reproduced: false`, clean run) | Diverged, invalid bundle, nonconformance, or incomplete | `3`: adapter launch / infra / CLI error |
| `geo replay <finding>` (sandbox) | `property_reproduced` (failure IS reproduced) | — | — | `3`: not reproduced, diverged, or runner error |
| `geo replay <finding> --clean-worker` | Clean-worker replay criterion met | — | `incompatible` (workspace/revision mismatch) | `3`: criterion not met, diverged, or infra error |
| `geo shrink <finding>` | Minimized witness accepted and confirmed across clean resets | — | Not accepted (flaky or could not confirm) | `3`: runtime/infra error |
| `geo stability` / `geo model-upgrade` | No rule violation in completed samples | Confirmed rule violation in at least one sample | Any sample `unknown`, undecided, or not run | `3`: infra/provider/consent error |
| `geo charter validate` / `geo check-level` | Valid `geometer.charter/1` (or level evaluated cleanly) | Schema/validation error or target level unmet | — | `64` / non-zero: malformed syntax or CLI usage error |
| `geo bench` | Benchmark run completed (inspect JSON `recommended_candidate_id` and per-candidate `status`) | Validation error, baseline regression gate failure, or failed spec check | — | Non-zero / `3`: provider, consent, or budget error |
| `geo-verify` (`verify-envelope`, `assessment`, pack) | Verified (`cryptographic_verified` or `structural_envelope_verified` — inspect JSON depth) | `invalid`: tampered digest, bad signature, broken chain, downgrade, or invariant failure | — | `3`: `unsupported` schema/profile; `64`: CLI usage error |
| `geo workload run` | Workload ran with no approved-rule violation | Approved rule violated | Node could not run / incomplete evidence | `3`: infra error |
| `geo workload replay <recipe>` | Every replay run matched | — | Recipe cannot claim replay (gaps) | `3`: replay diverged |
| `geo env reset <instance>` | Reset barrier verified cleanly | — | Incomplete reset receipt | `3`: infra error |

## 3. Automation Rules for Coding Assistants

1. **Never equate exit `2` with exit `0`.** Exit `2` always means incomplete evidence, unexercised paths, incompatibility, or nonconformance. Surface the exact `reasons` / `unmet` fields to the user.
2. **Never skip JSON parsing on exit `0` for `geo bench` or `geo-verify`.**
   - `geo bench` can exit `0` with `recommended_candidate_id: null` when every candidate had violations, unknown outcomes, or missing required faults.
   - `geo-verify verify-envelope` exits `0` for both `cryptographic_verified` and `structural_envelope_verified`; always report which depth was achieved.
3. **Distinguish reproduction (`geo replay`) from fix confirmation (`geo verify`).**
   - Before editing code: run `geo replay` and confirm the bug reproduces (exit `0`).
   - After editing code: run `geo verify <finding>` (expect exit `0`, `no_longer_reproduced`) or, for a `geo/2` stdio adapter, re-run `geo explore --adapter ...` (expect exit `0`, `outcome: "clean"`) and `geo replay --adapter ... --bundle ...` (expect exit `1`, `reproduced: false`, with zero `divergence` or `nonconformance`).
