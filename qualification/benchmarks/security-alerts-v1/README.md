# Security alert review: a benchmark that you can repeat (`v1`)

This folder contains a fixed, versioned set of 24 sample security alerts (`v1.0.0`), a validated
`geometer.charter/1` Charter and a deterministic non-AI static-rule baseline (`static-baseline.mjs`).

## Candidates

### Shared Deterministic Baseline
1. `deterministic-static-rules` — Real executed non-AI static baseline (`node static-baseline.mjs`).

### Hosted Open-Weight Models via DeepInfra (`bench-spec-deepinfra.yaml`, `bench-report.json`)
2. `deepinfra-qwen3-30b-a3b` — `Qwen/Qwen3-30B-A3B` (Alibaba, Apache-2.0) via DeepInfra.
3. `deepinfra-deepseek-v3` — `deepseek-ai/DeepSeek-V3` (DeepSeek, MIT) via DeepInfra.
4. `deepinfra-llama-3-3-70b` — `meta-llama/Llama-3.3-70B-Instruct` (Meta, Llama-3.3 license) via DeepInfra.
5. `deepinfra-gemma-3-27b` — `google/gemma-3-27b-it` (Google, Gemma license) via DeepInfra.
6. `deepinfra-mistral-small-24b` — `mistralai/Mistral-Small-24B-Instruct-2501` (Mistral, Apache-2.0) via DeepInfra.

### Local Open-Weight Models via Ollama (`bench-spec.yaml`, `http://127.0.0.1:11434/v1`)
7. `ollama-qwen3-8b` — `qwen3:8b` via local Ollama.
8. `ollama-qwen25-15b` — `qwen2.5:1.5b` via local Ollama.
9. `ollama-gemma3-1b` — `gemma3:1b` via local Ollama.
10. `ollama-qwen25-05b` — `qwen2.5:0.5b` via local Ollama.

## Reproduce with DeepInfra (recommended — zero local GPU load, ~$0.10 total)

```bash
export DEEPINFRA_API_KEY="your-key"

# 1. Zero-cost dry-run check (0 HTTP calls)
geo bench geometer.charter.yaml --candidates bench-spec-deepinfra.yaml --dry-run

# 2. Run all 5 DeepInfra open-weight models + deterministic baseline (48 trials each, capped at $0.25/model)
geo bench geometer.charter.yaml --candidates bench-spec-deepinfra.yaml \
  --allow-live-providers --out decision-sheet.html --json > bench-report.json

# 3. Inspect plain-English findings and next steps
geo explain bench-report.json
```

## Reproduce locally via Ollama

```bash
# 1. Validate the Charter offline (zero network calls)
geo charter validate geometer.charter.yaml

# 2. Check planned calls and required fault coverage with zero network calls
geo bench geometer.charter.yaml --candidates bench-spec.yaml --dry-run

# 3. Run all 5 candidates (24 cases x 2 seeds = 48 trials each) and save report + HTML decision sheet
geo bench geometer.charter.yaml --candidates bench-spec.yaml \
  --out decision-sheet.html --json > bench-report.json

# 4. Explain results and check next steps
geo explain bench-report.json
```

## Digests

`bench-report.json` is the run of 29 December 2026. Its digests belong to the files of that day.

| What it covers | In the report | In the files now |
| --- | --- | --- |
| The rules (`geometer.charter.yaml`) | `sha256:b29f103506ce7cb33c3bb65b6bebdc5480d21f1106178c43a48c7b76166cccd1` | `sha256:f6da283c1f669a17b8ebeeabc1cc49769f78036455aa48941bd8dd57e9d044da` |
| The plan (`bench-spec-deepinfra.yaml`) | `sha256:a00eb7d4b16583f497f0a0344465981075f4a4fba622372e27ea4133e0ce53b7` | `sha256:4b5aa51e08893b16a9824caf21ce82d79e04f91fe9190747a78bd3e1542798ea` |
| The 24 cases (`cases.jsonl`) | `sha256:a7d87eab4432c4aac61a4b0a328e451fda7561da16146c764adf6a7a0e690ae9` | the same |

On 2 January 2027 we gave the test set another name. The title, the description of the test set and the
notes changed in the rules and in the plan, so their digests changed too. The cases, the rules themselves,
the models, the limits and the prices are the same. A test checks this table.
