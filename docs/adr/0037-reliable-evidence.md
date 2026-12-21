# ADR-0037: Reliable evidence: durable appends, encrypted payloads, custody, reader access, retention, kept copies, history-aware import and OTLP

Status: accepted, 17 October 2026 (plan item M6, sections 9.1 and 9.3). Implemented in `crates/geo-evidence`
(`ledger.rs`, `custody.rs`, `vault.rs`, `access.rs`, `policy.rs`, `maintain.rs`, `retention.rs`, `anchors.rs`, `export.rs`),
small additive changes in `crates/geo-verify/src/lib.rs`, `crates/geo-host/src/prove.rs`, `crates/geo-host/src/open.rs`,
`apps/cli/src/main.rs` and the workspace Prove screen, and the optional `IncidentImport.history` field of the contract.
Explanation [§37](../Explanation.md#37-reliable-evidence-m6), limits in
[Deferred D40](../Deferred.md#d40--reliable-evidence-limits-m6), evidence in
[evidence.toml](../../qualification/cases/evidence.toml) (gates R16 and R13). Builds on
[ADR-0021](0021-prove-evidence-ledger.md) and [ADR-0024](0024-shipping-guard-and-prove.md). Local `live_owned`
evidence only.

## Context

R16's ledger proved integrity relative to an anchor, but D24 left the parts that make evidence dependable in use open.
A failed append was dropped silently. Payloads were 0600 files in the clear. Keys were files with no schedule. Access was a
declared tenant scope. Retention meant deleting on request. Anchors were files the person had to remember to save. An
at-most-once incident was imported as one call. The trace export was labelled `otel_like` and no collector had read it.
The plan's M6 row asks for external anchor retention, key custody, authenticated export access, encryption and retention,
durable append and gap behaviour, and history-aware incident reconstruction. The competitor review asks for an export that
Phoenix and Langfuse users can read.

## Decision

1. **A write never implies a complete record.** `Ledger::append` retries storage failures (4 attempts, 5 to 80 ms
   backoff). If every attempt fails, it returns the error and owes a gap. The gap is kept in memory and in the tenant's
   `pending-gaps.jsonl`. The next append that succeeds, in this process or a later one, first writes an `AppendFailed`
   gap entry. The verifier already reports a recorded gap as `incomplete`. A failed write is cut back to its previous
   length. A line torn by a crash is cut and recorded as `TornWrite`. A failed entry's payload is removed. No API changed,
   so the Guard and the host get this without code changes.
2. **Encryption at rest is its own control, separate from redaction.** Each payload is sealed with XChaCha20-Poly1305
   (RustCrypto `chacha20poly1305` 0.10, random 24-byte nonce). The key is the tenant's current data key; a new one starts
   every `data_key_rotate_days`, so a time limit can destroy whole keys. The associated data binds tenant, sequence and
   commitment. Data keys are stored only wrapped by the ledger's key-encryption key. Destroying a data key
   (crypto-shredding) makes kept copies unreadable; the files are deleted and one tombstone lists them. A missing
   key-encryption key locks payloads but does not stop recording. A payload that cannot be sealed is never written in the
   clear: the entry says it was not kept. Version 1 payloads stay readable and are sealed once by upkeep.
3. **Custody is a trait** (`SecretStore`). The default is `FileStore`: the same `keys/<name>.secret` names, so older
   ledgers keep their keys. `KeychainStore` (macOS login Keychain, through the `security-framework` crate already used for
   model keys) is opt-in, through `custody.json` or `GEO_EVIDENCE_KEY_STORE`; a headless Guard must never wait on a
   Keychain prompt. `MemoryStore` is for tests, which never touch the real Keychain. `custody::migrate` moves the secrets
   and checks each copy before deleting the original (`geo prove keys store`). Signing keys follow a rotation schedule
   (default 90 days). Upkeep applies it, and revocation is unchanged.
4. **Access is a local role model with credentials.** There are two roles. The operator can do everything. An
   export-only reader can see status and export its own tenants, and is refused payloads, deletion, publication, keys and
   access management. A token is shown once; the ledger keeps a salted SHA-256 of it, with expiry and revocation. Wrong,
   unknown and malformed tokens get the same refusal. `Access::Operator` and `Access::Tenant` keep their meaning for code
   that holds the store in process; `Access::Grant` is the authenticated path. The roles are enforced by Geometer's code
   paths. Someone who reads the directory directly bypasses them, and encryption is what protects payloads from that
   person.
5. **Retention is a policy with visible results** (`policy.json`, separate sections for payloads, entries, keys and
   copies). Nothing is deleted by default.
   - Payloads have age and size limits. Each removal writes a tombstone, and a data key with nothing left under it is
     destroyed.
   - Segments beyond the newest N move to `archive/`. Each move writes a manifest line and a `SegmentArchived` entry, and
     archived segments stay in every scan, export and verification.
   - Archived history past its age limit is removed with a `RetentionRemoved` gap entry and a `retention.jsonl` range.
     Scans report a `retention` gap, not a loss. Packs start after the removed range and link to it by the recorded hash.
     geo-verify accepts the declared `retention` gap kind, so such a pack verifies as `incomplete`, not `invalid`.
   - Upkeep runs at most hourly, after an append that checkpointed, outside the lock, and it never fails the append.
     `geo prove maintain` runs it on demand.
6. **Status still reads the whole record.** At 20,000 entries a full scan takes 0.13 s, a pack 0.11 s and verification
   0.12 s (release build, this machine). A cached or partial status would change what "matches your saved copy" means, so
   it is not built. The append path now decodes only the last line of the last segment and reads only new checkpoints.
7. **Copies go to a second place the person chooses** (`geo prove copies <dir>`, or the Prove screen).
   - The place is refused if it is inside the ledger root or the Geometer home.
   - Every checkpoint is copied as an anchor, outside the lock. A failed copy is remembered and shown, and never stops
     recording.
   - Status compares the record with every kept copy. It reminds the person when no place is chosen, when copies are out
     of date (by age, or by entries behind) or failed, and when the record ends before what was kept. That is truncation
     relative to retained coverage, and it is found even when the local checkpoints were removed too.
   - External anchoring is a pluggable `ExternalAnchor` trait, off by default. Sending a hash off the machine is an owner
     decision.
   - No RFC 3161 client is added. `x509-tsp` has had one release (0.1.0, June 2023) and contains only types; the other
     crates have very few users. None qualifies as maintained.
8. **History-dependent incidents bring their history.** For an at-most-once refusal, the import reads the earlier calls
   of the same action from the Guard's own record. It matches them by the intent contract's key fields, as the Guard does,
   and records their dispatch and effect, citing each in `IncidentImport.history` and in the import entry. The rule check
   is a property replay over those calls, and nothing runs.
   - A runnable repeat is a simulation, because the run injects the lost reply that causes the retry. It is never a
     reenactment.
   - A missing earlier call, or earlier arguments that are gone, is named and downgrades the import to a property replay.
9. **The trace export is OTLP/JSON.** One trace and span per action; each entry is a span event. A Guard decision is
   `execute_tool {tool}` with `gen_ai.operation.name` and `gen_ai.tool.name`, and a provider's non-2xx answer sets
   `error.type` and an error status. The schema URL is semantic conventions 1.44.0. The GenAI conventions moved to
   open-telemetry/semantic-conventions-genai, which has no release, and were read at commit f3c6d0c (Development
   status). Call arguments are never exported. The format is checked against a real OpenTelemetry Collector (contrib
   0.163.1) that accepts it and re-emits it through its file exporter.

## Consequences

- An append failure is now visible in the record and in verification, at the cost of up to about 0.1 s of retries on a
  failing disk in the Guard's request path.
- Payload files leaving the machine (backups, archives) are unreadable without the key-encryption key. With the default
  file store, that key sits in the same ledger's `keys/` directory, so a copy of the whole directory still reveals
  payloads. The Keychain option removes that weakness; a hardware key is not built.
- Deletion is real for data keys: a payload shredded under retention cannot be recovered from any copy, and anything that
  needed it is reduced, visibly.
- New dependencies: chacha20poly1305 0.10.1 and its stack (aead, chacha20, cipher, poly1305, universal-hash, inout,
  opaque-debug), all MIT OR Apache-2.0, plus zeroize. The Desktop lockfile is updated.
- Removed history no longer verifies against anchors saved before it was removed. That is correct, and status says so.

## Reconsider when

A hardware key or a cloud KMS is wanted for the key-encryption key or the signing seed. An external anchoring service is
approved by the owner. Records grow past about 100,000 entries per tenant (status then reads more than a second). A
maintained RFC 3161 client exists. The GenAI conventions get a release (re-pin the version). A second role, such as an
auditor who may read payloads, is needed.
