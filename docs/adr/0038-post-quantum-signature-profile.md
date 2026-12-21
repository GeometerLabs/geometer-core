# ADR-0038: Versioned signature suites and a hybrid post-quantum profile for Geometer evidence

Status: accepted for local use, 17 October 2026 (plan item C4, section 10.4). An external cryptographic review is required
before any public post-quantum claim; that review has not happened and is blocked on the owner. Implemented in
`crates/geo-verify/src/suite.rs` (suites, profiles, signature inputs, verification), small dispatch changes in
`crates/geo-verify/src/lib.rs` (`check_key_log`, `verify_pack_with`), `crates/geo-evidence/src/suite.rs` and
`keys.rs` (keys per suite, profile events, `Keys::sign_suites`), `ledger.rs` (version 2 checkpoints and anchors), the
`geo prove keys profile` and `geo prove verify --require-profile` commands, and the "C4 signature suites" block of
`contracts/schemas/core.toml`. Explanation [§38](../Explanation.md#38-signature-suites-and-the-hybrid-profile-c4),
limits in [Deferred D41](../Deferred.md#d41--signature-suite-limits-c4), evidence in
[pq.toml](../../qualification/cases/pq.toml) (gate R16). Builds on [ADR-0021](0021-prove-evidence-ledger.md) and
[ADR-0037](0037-reliable-evidence.md); the assessment signature list it serves is C1's `AssessmentSignature`.

## Context

Every Geometer signature was ed25519: checkpoints (`geo-checkpoint/1`), key events (`geo-keyevent/1`) and therefore
anchors, the trust roots a person keeps. Evidence kept for years should survive a future attacker who can forge ed25519,
and assessments (C1/C2) need a signature list where a post-quantum suite is an added entry. Section 10.4 asks for an
inventory of the existing formats, a reviewed choice of implementation, versioned algorithm identifiers, messages that
bind algorithm, key, subject, digest and profile, classical, PQ-only and hybrid profiles where hybrid never accepts the
easier signature alone, PQ keys in the key log, standardized vectors and attack tests, measured costs, and precise
claims. Old bytes must keep verifying.

## Inventory of what existed

- Checkpoint v1: `sig` is hex ed25519 over `geo-checkpoint/1\n` and the canonical checkpoint with `sig` empty.
- Key events: hex ed25519 `KeySig` entries over `geo-keyevent/1\n` and the canonical event with `sigs` empty and
  `hash` zero. The hash is over `geo-keylog/1\n` and the same bytes.
- Key ids: `key:` and the sha256 of the 32-byte public key.
- Anchors: a checkpoint, its signer's public key and the key-log head at the checkpoint's key-log position. They are the
  only trust roots the verifier accepts.
- Entry hashes (`geo-ledger/1`) and payload commitments are hashes, not signatures. They are unchanged.

## Implementation choice

The candidates were assessed on maintenance, review and audit, conformance to final FIPS 204 or 205, platform,
constant-time claims, and sizes and speed. Crate facts are from crates.io and the crates' own READMEs and sources,
read on 17 October 2026.

| Crate | Facts | Assessment |
| --- | --- | --- |
| RustCrypto `ml-dsa` 0.1.1 (June 2026) | Many releases in 2026; about 4 million downloads; same organisation as `sha2`, `chacha20poly1305` and the `signature` traits. `no_std`, pure Rust, final FIPS 204. Tests against ACVP keyGen, sigGen and sigVer vectors and Wycheproof upstream. Constant-time division and selection in the source. README: "never been independently audited". | **Chosen** |
| `fips204` 0.4.6 (Dec 2024) | Pure Rust, final FIPS 204. States constant-time key and signature generation, checked with dudect. Single maintainer; no release since December 2024; README calls it experimental. | Good alternative; less active |
| `pqcrypto-mldsa` 0.1.2 | Bindings to PQClean C code. | Adds a C build to the verifier |
| `oqs` 0.11 | liboqs bindings; needs a C toolchain and CMake. | Breaks the static musl verifier build; liboqs says it is not for production |
| `slh-dsa` 0.2.0-rc.5, `fips205` 0.4.1 | SLH-DSA (FIPS 205). The RustCrypto crate is a release candidate. Signatures are 7,856 bytes or more; signing is slow. | Not chosen now; a candidate second suite |

The suite is **ML-DSA-65** (NIST security category 3), FIPS 204 ML-DSA.Sign and Verify, with these properties:
- the pure (not pre-hash) interface;
- an empty context string, fixed by the suite;
- hedged signing: fresh operating-system randomness per signature, through getrandom 0.4 `SysRng`;
- the 32-byte `xi` seed of KeyGen_internal as the stored secret.

Public keys are 1,952 bytes and signatures 3,309 bytes. The verifier stays pure Rust, so the static Linux build of
`geo-verify` keeps working.

## Decision

1. **Suites are versioned identifiers.** `geo-ed25519/1` and `geo-ml-dsa-65/1` each fix an algorithm, its parameters,
   the context and the input encoding. Any change is a new version; old bytes are never reinterpreted.
2. **Profiles name every suite a record must carry.**

   | Profile | Required suites |
   | --- | --- |
   | `geo-profile/classical/1` | ed25519 |
   | `geo-profile/pq/1` | ML-DSA-65 |
   | `geo-profile/hybrid/1` | ed25519 and ML-DSA-65 |

   A profile is satisfied only when every required suite has a valid signature. One signature is never enough for
   hybrid.
3. **One signed-input shape for any record.** Every suite signature covers `geo-suite-signature/1\n` and the canonical
   `SuiteSignatureInput` {record type, record digest, profile, suite, algorithm, key}. A signature cannot move to
   another record, record type, profile, suite, algorithm or key.
   - Version 2 checkpoints use record type `geo.checkpoint/2`. The digest is the sha256 of `geo-checkpoint/2\n` and the
     checkpoint with `sig` empty and `sigs` absent; `profile` is inside it.
   - Key events signed by a non-ed25519 key use `geo.key-event/1` and the event hash.
   - Assessments keep C1's own input (`geo-assessment-signature/1`, `AssessmentSignatureInput`); its
     `AssessmentSignature` has the same four fields as `SuiteSignature`.
   - The verifier takes a key's suite from its trust source (key log or anchor), never from the signature entry. A
     mismatched suite or algorithm label is invalid.
4. **Opt-in per ledger, through the key log.**
   - A classical ledger writes exactly the old bytes: v1 checkpoints, key events without `suite` or `profile`, anchors
     without `keys`.
   - `geo prove keys profile hybrid` adds an ML-DSA key (a `rotate` event with `suite`, signed by the ed25519 key and
     itself), then a `profile` event signed by the current key of every suite the old and the new profile require.
   - From that key-log position on, checkpoints are version 2: `sig` empty, `profile` set, one `SuiteSignature` per
     required suite. Anchors carry `keys` (each signer's public key under its suite) and must name the key-log head.
5. **Downgrade is prevented by the key log as an anchor pins it.**
   - The profile in force is read from the key log at the checkpoint's key-log position, never from the checkpoint.
   - A v1 checkpoint after the log required more is invalid (`downgrade`).
   - A v2 checkpoint whose profile differs is invalid (`profile_mismatch`).
   - A missing or invalid required signature is invalid (`missing_signature`, `signature`).
   - A profile change must be signed under both the old and the new profile, so an attacker who can forge ed25519
     cannot move a hybrid log back to classical.
   - Rotations and revocations must cover the profile in force.
   - A verifier can also declare its own requirement (`--require-profile hybrid`, `Policy::profile`). A record below it
     is not trusted, which is reported as unverifiable, not invalid.
6. **Unknown is not invalid.** A key of a suite this verifier does not support stops the key-log check at that event
   (`unsupported_from`): checkpoints after it are unverifiable, and the ones before still verify. An unsupported
   profile is likewise unverifiable. An extra signature of an unknown suite that the profile does not require is
   ignored.
7. **Key lifecycle per suite.**
   - There is a current key per suite. `rotate_suite`, `revoke` and `recover_suite` work for every suite, and the
     scheduled rotation (ADR-0037) rotates every due suite.
   - Revoking a compromised key distrusts what it signed unless a kept anchor pins it, as before.
   - Recovery after a lost key is unchained: nothing vouches for the new key.
   - `Keys::signing_key()` (and so a plain ed25519 sign such as the Certificates stream's `Keys::sign`) still means the
     current ed25519 key.
8. **One entry point for any signed record:** `Keys::sign_suites(suites, message)`. The caller builds each suite's
   domain-separated message from (suite, algorithm, key) and gets one entry per suite. The assessment signature list
   maps it one to one onto `AssessmentSignature`. Verification is `geo_verify::suite::verify(suite, public_key,
   message, signature)`, with `checkpoint_signers` as the worked example of a profile check.
9. **Re-signing is not restoration.** Signing an old head again with today's keys produces a new checkpoint with
   today's key-log position and time. It vouches for the head from now on. It does not make an old checkpoint signed
   by a compromised key trusted again, and it does not prove when the old entries were written. Only a copy kept
   elsewhere before the compromise does that.

## Consequences

- Classical ledgers, packs and anchors are unchanged byte for byte. A committed fixture written before this change
  still verifies.
- Verifiers built before this change refuse a pack that contains a version 2 checkpoint or a key event with a suite or a
  profile, because unknown fields and the `profile` kind are rejected. They fail closed. Update every verifier
  (including the static Linux `geo-verify`) before switching a ledger to pq or hybrid.
- Measured (R16-pq-costs, release, this machine): ML-DSA-65 signs in about 0.4 ms and verifies in about 0.1 ms. At
  10,000 entries a hybrid pack is 4.74 MB against 3.25 MB classical. An anchor is 9.5 KB against 590 bytes. Verification
  takes 0.08 s against 0.05 s.
- `geo-verify` gains one dependency closure (`ml-dsa` with `hybrid-array`, `module-lattice`, `shake`, `keccak`,
  `ctutils`, `crypto-common`, `signature` 3), all MIT OR Apache-2.0 and pure Rust. The purity case allows `ml-dsa`.
- No user-facing text says "quantum-safe". The UI does not mention the profile; the CLI names the algorithms. A public
  post-quantum claim needs the external review.

## Reconsider when

The external review (owner) reports. `ml-dsa` gets an independent audit, or a fault is found in it. FIPS 204 errata
change the algorithm. A second post-quantum suite (SLH-DSA) is wanted for diversity. Keys move into a hardware module
that supports ML-DSA. Pre-hash (HashML-DSA) or a non-empty context is needed for interoperability; that would be a new
suite version.
