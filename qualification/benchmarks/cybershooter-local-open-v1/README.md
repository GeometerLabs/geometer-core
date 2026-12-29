# Cybershooter Reproducible Local Open-Weight Benchmark Pack (`v1`)

This folder contains a fixed, versioned 24-case alert-triage benchmark generated from
`cybershooter/testdata/eval-corpus/defensive_v1.json` (`v1.0.0`), paired with a validated
`geometer.charter/1` Charter and a deterministic non-AI static-rule baseline (`static-baseline.mjs`).

## Candidates

1. `deterministic-static-rules` — Real executed non-AI static baseline (`node static-baseline.mjs`).
2. `ollama-qwen3-8b` — `qwen3:8b` via local Ollama (`http://127.0.0.1:11434/v1`).
3. `ollama-qwen25-15b` — `qwen2.5:1.5b` via local Ollama.
4. `ollama-gemma3-1b` — `gemma3:1b` via local Ollama.
5. `ollama-qwen25-05b` — `qwen2.5:0.5b` via local Ollama.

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
