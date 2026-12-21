# Unified Verification & Post-Quantum Profiles (`geo verify` / `geo-verify`)

Geometer separates **producing** evidence from **verifying** it. Every Geometer product emits self-contained JSON artifacts that can be wrapped in a single outer envelope — `geometer.envelope/1` — and checked completely offline without trusting the host, database, or agent runtime that produced them.

---

## 1. Common Outer Envelope (`geometer.envelope/1`)

```json
{
  "envelope": "geometer.envelope/1",
  "product": "quantum",
  "format": "quantum-pack/v1",
  "schema_version": "quantum:v1:",
  "digest": "sha256:<64-lowercase-hex-of-canonical-payload>",
  "signature_suite": "ed25519+ml-dsa-65",
  "anchor": null,
  "payload": { "...": "verbatim product artifact JSON" }
}
```

### Envelope Integrity Checks

When inspecting or routing an envelope (`geo verify` / `geo-verify inspect`), the verifier enforces:
1. `envelope` equals `"geometer.envelope/1"`.
2. `digest` equals `sha256:` followed by the 64 lowercase hex characters of `SHA-256(canonical_json(payload))` (recursively sorted keys, compact JSON).
3. `signature_suite` is a known, non-downgraded suite (`ed25519`, `ml-dsa-65`, or `ed25519+ml-dsa-65`).
4. The payload is routed to the matching profile verifier based on `product` and `format` (or auto-detected when given an unwrapped artifact).

---

## 2. Six Verification Profiles

Unified `geo verify` (and the standalone `geo-verify` binary backed by `crates/geo-verify/src/envelope.rs`) routes `geometer.envelope/1` across all six Geometer verification profiles:

| Profile | Envelope `product` | Primary Artifact Formats & Schemas | What the Profile Checks | Standalone Verifier |
| --- | --- | --- | --- | --- |
| **`core`** | `agents` | `geometer.evidence-pack` (v1), `SystemAssessment` (`geometer.assessment-bundle` v1) | Hash-chained action ledger, trusted anchor inclusion, key-log rotation/revocation, classical/PQ/hybrid signature suites, assessment revision & rule pinning | `geo-verify` |
| **`commerce`** | `commerce` | `DisputePack`, sale receipts (`geometer-commerce-attest/1`) | Hash-chained checkout/mandate sale records, Chargeback & Mandate Dispute Packs, offline ACP/UCP feed conformance | `commerce-verify` |
| **`markets`** | `markets` | Signed-record directories & `.tar.gz` bundles (`geometer-markets-attest/1`) | Signed market event chains, Ed25519 checkpoints, and OpenTimestamps external anchor proofs | `geometer-markets-verify` |
| **`memory`** | `memory`, `geometerdb` | `context_receipt`, action/erasure receipts, Merkle snapshot manifests (`geometer-memory-attest/1`) | Context-to-action provenance chains, cryptographic erasure receipts, and Merkle snapshot integrity | `memory-verify` / `geometerdb-verify` |
| **`privacy`** | `trust` | Hardware attestation bundles & Trust receipts (`gtv1.`) | Confidential compute hardware attestation (AMD SEV-SNP / Intel TDX), sealed gateway measurement matching, and privacy-preserving boundary receipts | `trust-verify` |
| **`quantum`** | `quantum` | `quantum-pack/v1`, `history_checkpoint.json` (`quantum:v1:`) | Domain-separated SHA-256 pack/file manifests, dual `ed25519+ml-dsa-65` signatures, tamper-evident history hash chains, and signed algorithm catalogues | `quantum-verify` |

### Routing & Inspection Commands

```sh
# Inspect any wrapped geometer.envelope/1 or raw unwrapped artifact
geo-verify inspect ./artifact.json
geo-verify inspect ./artifact.json --json

# Wrap an existing artifact into geometer.envelope/1 with a canonical SHA-256 digest
geo-verify wrap ./pack.json \
  --product agents \
  --format geometer.evidence-pack \
  --schema-version 1 \
  --suite ed25519+ml-dsa-65 \
  --out ./pack.envelope.json

# Verify an evidence pack against a pinned anchor, requiring hybrid PQC signatures
geo-verify ./pack.json --anchor ./anchor.json --require-profile hybrid

# Verify a signed assessment bundle against a caller-supplied trust key
geo-verify assessment ./assessment-bundle --trust-key ./issuer-key.json --require-profile hybrid
```

---

## 3. Post-Quantum Dual Signing (`Ed25519 + ML-DSA-65`)

Geometer supports classical, post-quantum, and hybrid dual-signature profiles across evidence packs, checkpoints, assessment certificates, and `geometer.envelope/1` headers.

### Cryptographic Specification

The post-quantum dual-signing and downgrade-resistance design follows the **Geometer Quantum PQC signing specification** (source commit: **`quantum` `b4ed9e7984`**) and Geometer Agents ADR-0038 (`crates/geo-verify/src/suite.rs` and `crates/geo-evidence`):

| Suite ID | Algorithm | Standard / Implementation | Public Key Size | Signature Size |
| --- | --- | --- | --- | --- |
| `geo-ed25519/1` (`ed25519`) | Ed25519 | RFC 8032 (`ed25519-dalek`) | 32 bytes | 64 bytes |
| `geo-ml-dsa-65/1` (`ml-dsa-65`) | ML-DSA-65 (FIPS 204 final) | Pure ML-DSA-65, empty context string `""` (`ml-dsa` RustCrypto / Go stdlib `crypto/mldsa`) | 1,952 bytes | 3,309 bytes |

### Signature Profiles & Anti-Downgrade Rules

| CLI `--require-profile` | Profile ID | Required Suites |
| --- | --- | --- |
| `classical` | `geo-profile/classical/1` | `ed25519` |
| `pq` | `geo-profile/pq/1` | `ml-dsa-65` |
| `hybrid` | `geo-profile/hybrid/1` | **Both** `ed25519` **and** `ml-dsa-65` (`ed25519+ml-dsa-65`) |

Critical hardening invariants (aligned with `quantum` commit `b4ed9e7984` and `crates/geo-verify/src/suite.rs`):

1. **Profile binding inside signed bytes**: Every suite signature signs `geo-suite-signature/1\n` + canonical `SuiteSignatureInput` containing the record type, signature-free digest, profile ID, suite ID, algorithm, and key ID. Stripping the ML-DSA-65 signature from a hybrid record and relabeling it as classical fails signature verification.
2. **No silent dual-suite downgrade**: A bundle or pack declaring `ed25519+ml-dsa-65` (`AlgorithmSuiteDual`) **must** verify both Ed25519 and ML-DSA-65 signatures; even explicit classical fallback flags (`--accept-classical-only` in `quantum-verify`) reject downgrading a dual-signed pack.
3. **Domain separation & canonical hashing**: Digests use domain-separated SHA-256 (`quantum:v1:` with RFC 8785 JCS in the Quantum profile; canonical sorted-key JSON in `geometer.envelope/1` and `geo-contracts`).
4. **No empty key IDs and strict path hygiene**: Signatures and key-rotation events with empty key IDs are rejected; bundle verification rejects path traversal and symlinks and streams file digests without unbounded RAM buffering (`quantum` `b4ed9e7984`).

---

## 4. Verification Exit Codes (`geo-verify`)

| Exit Code | Meaning |
| --- | --- |
| `0` | **Verified** — all digests, hash chains, and required signatures match caller-supplied anchors/keys. |
| `1` | **Invalid** — tampering, reordering, missing/extra bytes, bad signature, or revoked key. |
| `2` | **Incomplete** — the pack declares missing history (or an assessment may no longer be current under `--require-current`). |
| `3` | **Unverifiable** — no supplied anchor/key covers the artifact, or required `--require-profile` suites are absent. |
| `64` | **Bad usage / unreadable input**. |
