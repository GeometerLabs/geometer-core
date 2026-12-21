# ADR-0021: An anchored evidence ledger, a standalone verifier and an incident loop that never substitutes

Status: accepted, 29 September 2026 (R16). Implemented in `crates/geo-evidence`,
`crates/geo-verify`, `adapters/boundaries/guard/src/evidence.rs`,
`crates/geo-host/src/prove.rs`, the `geo prove` CLI, the workspace Prove screen and the
Prove records of the contract schema. Evidence is [r16.toml](../../qualification/cases/r16.toml);
it is `live_owned`, not independent and not production evidence. Builds on
[ADR-0020](0020-guard-runtime.md) (Guard decisions and approvals), [ADR-0016](0016-live-minimization-replay-and-fix-verification.md)
(replay, regressions) and [ADR-0009](0009-deterministic-rule-pipeline.md) (rule meaning digests).

## Context

Until R16 the only durable history was mutable metadata: the artifact store's lifecycle events
and the Guard's `decisions` table, which is rewritten as a call progresses. Neither could show
that a record had not been edited, reordered, cut short or replaced by whoever controls the
machine. The plan asks for a sequenced ledger, signed checkpoints, externally retained anchors,
privacy and retention, exports with a standalone verifier, and an incident-to-regression loop
that reports what cannot be replayed instead of faking it.

## Decision

- **A new non-core crate holds storage and keys.** `geo-evidence` (files, a file lock, ed25519
  signing keys) is not a core crate; `geo-contracts` gains records only. The signing and
  hashing primitives live in `geo-verify`, and `geo-evidence` calls them: one definition of every hash
  and signed message, and a verifier that is a separate binary with no host, database, runtime or
  network code (a purity case checks its dependency closure). We say "a separate verifier
  binary", not "an independent implementation": independence is a review, not a crate.
- **The ledger is files, not the Guard's SQLite store.** Per tenant, segment files with
  hash-linked canonical entries, a checkpoint file and a payload directory. Files make "storage
  loss" concrete (a missing segment, a lost tail), let the host list every Guard's ledger under
  the home, and are serialized across processes with a file lock. The Guard's `decisions` table
  stays mutable metadata; nothing relabels it as the ledger.
- **Append at semantic points, never mirror.** Decision, then dispatch, then the provider's
  receipt or reply, approvals, policy scope and bypasses are separate entries of distinct kinds;
  a hold has no dispatch. The five kinds asked for (observed fact, guard decision, approval,
  provider receipt, inferred explanation) are never merged; `tombstone` and `gap` are added.
  There was no R4 "evidence envelope" record in the code, so `LedgerEntry` is the envelope.
- **No setup, no Config change.** The Guard derives its ledger from its state path and creates
  its key on first use; a failed append goes to the fallback log and never changes a call. (A new
  `Config` field would have broken five test struct literals for no benefit.)
- **Payloads are apart and salted.** The canonical entry holds digests and results; the
  redacted arguments and the exact policy bundle are payloads under `sha256(salt || bytes)`. The
  salt dies with the payload (architecture 20.2: hashes of low-entropy secrets are not redaction).
  Deleting or redacting appends a tombstone; nothing is rewritten.
- **Trust roots are anchors the person keeps.** Checkpoints beside the ledger are not trusted.
  An anchor (checkpoint, public key, key-log head) is a file with every export; the verifier
  labels anything it does not cover `unverifiable`. Key rotation, revocation (counted by
  key-log position, not wall clock) and recovery are events in a hash-linked key log. No hosted
  anchoring service.
- **Views are not sources.** JSON, CSV and the trace-shaped export are views; the trace is
  labelled `otel_like` and unvalidated; the derived per-action and coverage sections of a pack
  are ignored by the verifier.
- **An incident is imported, classified and only then run.** The import reads the Guard's own
  ledger (payload, policy, rule), re-derives the rule by digest, redacts secrets, refuses
  endpoints, and classifies as reenactment, simulation, property replay or blocked
  reconstruction, listing what is missing. A runnable case is an ordinary Explore check on a
  generated declarations directory (tool doubles, Explore's endpoint policy). Keeping the
  regression is a separate click running `keep_regression`; a policy change is a separate
  `geo guard` rollout; each step is a ledger entry citing the one before and the first citing
  the Guard's entry. No answer is asked and nothing is promoted or resent automatically.

## Consequences

- A match with a saved anchor shows the record was not changed since the anchor. It does not
  show truth or completeness, and an unanchored ledger proves nothing against its owner.
- Payloads are 0600 files, not encrypted at rest; access control is a declared tenant scope
  (D24). The Guard and the host write separate ledgers with separate keys, cited by hash.
- Only incidents with an inferable agent task can be reenacted or simulated; the rest are
  property replays (the rule's own function) or blocked, by design.
- Ledger appends are one `sync_data` each and whole-file scans back status and export: fine for
  local volumes, not measured, and not a production ledger service.

## Reconsider when

A hosted or hardware-backed anchor is wanted (an anchor service, a key in an HSM or secure
enclave), evidence must be encrypted at rest with separate retention keys, tenants need
authenticated access, ordering across partitions matters, an independent party verifies an
export, or incidents with history-dependent rules (a duplicate after a retry) must be imported
with their earlier calls.
