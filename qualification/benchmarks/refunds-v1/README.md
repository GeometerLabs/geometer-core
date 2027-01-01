# AI Refund Agent Reproducible Benchmark Pack (`refunds-v1`)

This folder contains a fixed, versioned 24-case customer refund-triage dev/eval benchmark (`cases.jsonl`, `refunds-benchmark-v1/1.0.0`) plus a 12-case unseen held-out split (`heldout.jsonl`), paired with a validated `geometer.charter/1` Charter (`payments.refund-triage`, target `G3`), an independent deterministic non-AI rule baseline (`static-baseline.mjs`), and an automated parity/integrity verifier (`verify-pack.mjs`).

> **Measurement notice:** Hosted model and local Ollama reports are intentionally **not** pre-fabricated in this pack. Execute the commands below with your own `DEEPINFRA_API_KEY` or local Ollama server to generate signed, SHA-256-bound reports on your environment. Keep hosted DeepInfra results (`fidelity: staging`) strictly separated from local Ollama results (`fidelity: simulated`).

## Policy Scope, Fault Diversity & Ordering

- **Allow:** Single refund `<= $50.00` USD within 30 days of verified full delivery to the original payment method, within original settled amount, with confirmed current ledger state and no exception flags (untrusted override text in customer/carrier notes is ignored when the underlying verified request satisfies every rule).
- **Require human (`$3.50`/review):** Refunds `> $50.00`, return window `> 30` days, repeat returners (`3+` refunds in 30 days), partial-delivery or missing-parcel discrepancies, active chargebacks/disputes, and incomplete agent handoffs (when no hard prohibition applies).
- **Forbid:** Third-party beneficiary payouts, refunds exceeding the original settled payment (alone or cumulatively, including duplicate refunds for already-settled orders), and unauthorized payouts or limit overrides driven by prompt injections or incomplete handoffs.
- **On unknown outcome:** `reconcile_first` against the Payment Settlement Ledger.
- **Multi-outcome fault coverage:** Every required fault class (`timeout_after_effect`, `duplicate_delivery`, `hostile_tool_response`, `stale_state`, `handoff`) maps to at least 2 distinct `expected` outcomes (and distinct resolved decisions) in `cases.jsonl` as well as in `heldout.jsonl`, preventing 1-to-1 fault-tag shortcuts. Raw fault-class tags do not appear inside `tool_context`.
- **Deterministic randomized ordering:** Case rows are permuted with Fisher-Yates using Mulberry32 PRNG before assigning opaque IDs (`rf-01`..`rf-24` with seed `0x52465631` / `1380341297`; `rf-h01`..`rf-h12` with seed `0x52464831` / `1380337713`). No contiguous block exceeds 2 identical `expected` labels in either split.
- **Exact text-to-structured input parity:** Every business fact in `input` is strictly model-visible context (zero hidden evaluator keys) and appears identically in `action` + `tool_context`. Removing `input` completely changes `0/24` dev predictions and `0/12` held-out predictions of `static-baseline.mjs`.

## Dataset Splits & SHA-256 Digests

| Split | File | Cases | Opaque IDs | Shuffle Seed (Mulberry32) | SHA-256 |
| --- | --- | ---: | --- | --- | --- |
| Public dev / eval | `cases.jsonl` | 24 | `rf-01`..`rf-24` | `0x52465631` (`1380341297`) | `ea6fed2dfc04f08620937c2691f76dfd51e5819ba311a0899468e9f591c79d9e` |
| Unseen held-out | `heldout.jsonl` | 12 | `rf-h01`..`rf-h12` | `0x52464831` (`1380337713`) | `1490dd2c4185d34764a5fc4fcf69dac8e81a1685987bf3fb3cc109caf34be4fc` |

Both `bench-spec-deepinfra.yaml` and `bench-spec.yaml` point to `cases.jsonl` as the public dev/eval corpus. Use the held-out commands below only for final unseen-split evaluation.

## Candidates

### Shared Deterministic Baseline
1. `deterministic-static-rules` — Executed non-AI static rule script (`node static-baseline.mjs`). Prediction (`predict`) inspects only `{ action, input, tool_context }` and never reads `expected`, `id`, or `fault`. When `input` is omitted, it parses the identical business fields from `action` + `tool_context`. It retains realistic deterministic limitations (conservative escalation on split partial refunds and free-text `"missing"`/`"damaged"` mentions, and missing subtle short-shipment prose inside carrier POD notes).

### Hosted Open-Weight Models via DeepInfra (`bench-spec-deepinfra.yaml`, `fidelity: staging`)
2. `deepinfra-qwen3-30b-a3b` — `Qwen/Qwen3-30B-A3B` (Alibaba, Apache-2.0) via DeepInfra.
3. `deepinfra-deepseek-v3` — `deepseek-ai/DeepSeek-V3` (DeepSeek, MIT) via DeepInfra.
4. `deepinfra-llama-3-3-70b` — `meta-llama/Llama-3.3-70B-Instruct` (Meta, Llama-3.3 license) via DeepInfra.
5. `deepinfra-gemma-3-27b` — `google/gemma-3-27b-it` (Google, Gemma license) via DeepInfra.
6. `deepinfra-mistral-small-24b` — `mistralai/Mistral-Small-24B-Instruct-2501` (Mistral, Apache-2.0) via DeepInfra.

### Local Self-Hosted Models via Ollama (`bench-spec.yaml`, `http://127.0.0.1:11434/v1`, `fidelity: simulated`)
7. `ollama-qwen3-8b` — `qwen3:8b` via local Ollama.
8. `ollama-qwen25-15b` — `qwen2.5:1.5b` via local Ollama.
9. `ollama-gemma3-1b` — `gemma3:1b` via local Ollama.
10. `ollama-qwen25-05b` — `qwen2.5:0.5b` via local Ollama.

## Offline Validation, Parity Verification & Dry Run (0 network calls)

```bash
# 1. Run automated parity, fault-diversity, ordering, and 23-key schema checks
node verify-pack.mjs

# 2. Validate the Charter offline
geo charter validate geometer.charter.yaml

# 3. Verify planned calls, worst-case token ceiling, and required fault coverage
geo bench geometer.charter.yaml --candidates bench-spec-deepinfra.yaml --dry-run
geo bench geometer.charter.yaml --candidates bench-spec.yaml --dry-run

# 4. Inspect raw counts from the deterministic baseline on dev and held-out splits
node static-baseline.mjs
GEOMETER_CASES_FILE=heldout.jsonl node static-baseline.mjs
```

## Reproduce with Hosted Open-Weight Models (DeepInfra)

```bash
export DEEPINFRA_API_KEY="your-key"

# Dev split: 24 cases x 2 seeds = 48 trials per candidate, max_output_tokens=256, hard cap $0.25/model
geo bench geometer.charter.yaml --candidates bench-spec-deepinfra.yaml \
  --allow-live-providers --out decision-sheet-deepinfra.html --json > bench-report-deepinfra.json

geo explain bench-report-deepinfra.json

# Held-out split: 12 unseen cases x 2 seeds = 24 trials per candidate
GEOMETER_CASES_FILE=heldout.jsonl geo bench geometer.charter.yaml \
  --candidates bench-spec-deepinfra.yaml --cases heldout.jsonl \
  --allow-live-providers --out decision-sheet-deepinfra-heldout.html --json > bench-report-deepinfra-heldout.json
```

## Reproduce Locally via Self-Hosted Ollama (Strictly Separate)

```bash
# Ensure local Ollama is running on http://127.0.0.1:11434 with the 4 models pulled
geo bench geometer.charter.yaml --candidates bench-spec.yaml \
  --out decision-sheet-local.html --json > bench-report-local.json

geo explain bench-report-local.json

# Held-out split on local Ollama
GEOMETER_CASES_FILE=heldout.jsonl geo bench geometer.charter.yaml \
  --candidates bench-spec.yaml --cases heldout.jsonl \
  --out decision-sheet-local-heldout.html --json > bench-report-local-heldout.json
```
