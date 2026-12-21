# ADR-0036: Assessment certificates: a versioned manifest with a content id, three separate axes and a signature list

Status: accepted, 17 October 2026 (plan section 10.1, work package C1). Implemented in the "C1 assessment
certificates" block at the end of [`contracts/schemas/core.toml`](../../contracts/schemas/core.toml), the generated
Rust, TypeScript and Python codecs, [`crates/geo-contracts/src/assessment.rs`](../../crates/geo-contracts/src/assessment.rs),
[`contracts/ts/src/assessment.ts`](../../contracts/ts/src/assessment.ts),
[`contracts/python/geometer_contracts/assessment.py`](../../contracts/python/geometer_contracts/assessment.py) and the
vectors and example in [`contracts/fixtures/assessment`](../../contracts/fixtures/assessment). Evidence is the R1
cases in [`assessments.toml`](../../qualification/cases/assessments.toml). Explanation
[§36](../Explanation.md#36-assessment-certificates); limits in [Deferred D39](../Deferred.md#d39--assessment-certificate-limits).
Builds on [ADR-0002](0002-generated-contracts.md) (one schema source), [ADR-0009](0009-deterministic-rule-pipeline.md)
(rule meaning digests) and [ADR-0021](0021-prove-evidence-ledger.md) (evidence ledger, checkpoints, key log).

## Context

Geometer produces rule results (`CheckResult`, `Finding`, `FixVerification`, `ModelUpgradeReport`), evidence packs
(R16) and runtime decisions (R15), but nothing that states, in one immutable and checkable record, "this subject was
assessed against these rules by this method, with these results and these limits". The plan (section 10) asks for a
`SystemAssessment` manifest that later work generates (C2), verifies and tracks over time (C3), signs with a
post-quantum suite (C4) and publishes (W3). The contract has to be right first, because codecs are generated once and
every later artifact's identity depends on it.

## Decision

1. **The assessment is its own record, apart from evidence packs and runtime approval.** It cites evidence by digest
   (trial records, findings, replays, packs, ledger entries, checkpoints, anchors, qualification runs) and never
   embeds or replaces it; an `EvidencePack` stays the source of sequenced evidence and a `GuardDecision` or `Approval`
   stays the record of what was allowed. An assessment authorizes nothing.
2. **Shape: `SystemAssessment { id, manifest, signatures }`.** `AssessmentManifest` holds everything an issuer states:
   schema version, artifact kind, issuer and times, subject, rules, methods, one finding per rule, evidence, claim,
   summary, verification policy and notes.
3. **Content id.** `id = "assessment:" + hex(sha256("geo-assessment/1\n" || canonical bytes of the manifest))`. The
   canonical bytes are the generated codec's (sorted keys, no whitespace, u64 as decimal strings, options omitted).
   The id is an ordinary contract `id` (75 characters). A manifest whose id does not match is refused in every
   language. The domain tag carries the version, so a later schema hashes under a different tag.
4. **What is inside the hash and what is not.** Signatures are outside it, so adding one never changes the id; the
   verification policy and the required suites are inside it, so a verifier can detect a stripped or swapped
   signature (the downgrade C4 must prevent). Integrity and applicability are not in the manifest at all: an issuer
   cannot attest its own authenticity, and applicability depends on status records and the time of reading.
5. **Three independent axes, never one badge.**
   - `AssessmentOutcome`, per rule, in the manifest: `violation_found`, `no_violation_observed_within_scope`,
     `unknown_or_incomplete`, `not_exercised`, `proved_for_declared_model`.
   - `AssessmentIntegrity`, judged by a verifier: `verified_against_trusted_inputs`, `unsigned`, `unverifiable`,
     `invalid`.
   - `AssessmentApplicability`, judged from status and expiry: `current_for_declared_subject`, `superseded`,
     `invalidated`, `withdrawn`, `expired`, `status_unknown`. `withdrawn` is added to the plan's list so that an
     issuer's withdrawal is not folded into invalidation, key revocation or expiry.
   - `AssessmentStanding` is the record a reader produces: the three axes as separate fields, with the status snapshot
     and trust policy used and plain reasons.
6. **Proof is gated.** `proved_for_declared_model` is valid only for a finding produced by a `formal_model_check`
   method that declares its model (name, source digest, checker, assumptions). No other method kind can produce it;
   an exhaustive search is still `bounded_exploration`. A `formal_model_result` claim needs such a finding.
7. **The summary is conservative and recomputed.** `summarize` gives `violation_found` if any rule, required or not,
   found a violation; otherwise `unknown_or_incomplete` if no rule is required, a required rule is unknown or not
   exercised, or a required evidence item's payload is deleted; otherwise `proved_for_declared_model` only if every
   required rule was proved; otherwise `no_violation_observed_within_scope`. The order is
   violation found < unknown or incomplete < no violation observed within scope < proved for the declared model; the
   summary is never `not_exercised`. The stored summary lists the rules per outcome, the required rules left
   unresolved and the required evidence that is missing, so a found violation does not hide incompleteness. A
   validator refuses a stored summary that differs from the recomputation.
8. **Limits stay with results.** Each finding carries unknowns, exclusions, assumptions, the weakest tool fidelity
   (`Fidelity`), the replay result (`ReproductionState`), the incident class when it came from runtime evidence and
   the actions with attempt and confirmed effect apart (`DispatchState`, `EffectState`). A rule whose binding in the
   method's mode is unsupported can only be `not_exercised` or `unknown_or_incomplete`; a rule the method lists as
   unexercised can only be `not_exercised`; a bounded exploration must state its budget; a held request cannot have
   an effect.
9. **Reuse, not duplication.** Rules are the existing `RuleVersion` (whose digest is re-checked against its meaning),
   `RuleBinding` (explore, guard and prove applicability) and `Review`; the subject uses `ProjectRevision` and
   `ModelPin` (wrapped with `AssessmentModelPrecision`, because a pin does not say whether its version is verifiable);
   methods use `SearchStrategy`, `SearchBudget` and `SearchReach`; evidence uses `PayloadState` and `EvidenceLink`.
   New names all start with `Assessment` (or are `SystemAssessment`), so they cannot collide with the existing
   `Finding`, `Review` or `Gap`.
10. **Signatures are a list of profile-shaped entries.** `AssessmentSignature { suite, algorithm, key, signature }`
    with `suite` and `algorithm` as open ids, not enums, so a reader that meets an unknown suite (for example a PQ suite
    added by C4) still decodes the manifest and reports that signature as unverifiable under its policy instead of
    rejecting the whole record. The signed bytes are `"geo-assessment-signature/1\n"` and the canonical
    `AssessmentSignatureInput { assessment, suite, algorithm, key }`: a signature cannot move to another assessment,
    suite, algorithm or key, and the assessment id already covers the subject and the policy. Signature bytes are
    `bytes` (base64), because PQ signatures run to kilobytes.
11. **Status is append-only and separate.** `AssessmentStatusEvent` records `issued`, `superseded` (with the
    successor), `invalidated` (with the triggers) or `withdrawn`, linked by assessment id and hash-linked per
    assessment (`"geo-assessment-status/1\n"`, hash zeroed, signatures empty). Key revocation stays in the key log
    (integrity) and expiry is computed from the claim (applicability); neither is a status change.
    `AssessmentStatusSnapshot` is what a reader used.
12. **Schema versions.** `manifest.schema` is a one-value enum (`geo_assessment_v1`). Every reader checks it before
    strict decoding and refuses any other value with `unsupported_schema_version`, so a newer manifest that also adds
    fields is reported as newer, not as an unknown field; at the codec level the same value is `unknown_variant`.
    There is no earlier version, so nothing migrates. A future version gets its own enum value and domain tag; a
    reader of version 2 must keep reading version 1 under version 1's rules and never rewrites stored bytes, because
    the id covers them. Nothing is ever read best-effort.
13. **Where validation lives.** In `geo-contracts` (`assessment.rs`), next to the codecs and the intent derivation,
    with no new dependency (sha2 and hex were already there), so the host (C2), the verifier (C3) and the CLI share
    one definition and the core-purity case still holds. TypeScript and Python implement the id, the schema-version
    refusal and the id check (`decodeAssessment`), checked against the same vectors; the semantic validation is Rust
    only (Deferred D39).

## Consequences

- C2 builds a manifest from completed inputs with `outcome_of_verdicts`, `summarize` and `assessment_id`, and runs
  `validate` before publishing; an incomplete run produces an `unknown_or_incomplete` manifest, not missing fields.
- C3 adds signing and verification on `signature_message`, judges integrity and applicability into
  `AssessmentStanding`, and uses `check_bindings` to report a wrong subject, rule, configuration or evidence binding.
- C4 adds a suite id and algorithm id and a key format; the manifest format does not change.
- W3 (another session) consumes the generated TypeScript types and the example. u64 fields (times, counts, seeds)
  arrive as `bigint` in TypeScript; optional fields are absent, not null. A viewer must not present a manifest as
  checked because `decodeAssessment` accepted it: that function checks the id and the schema, not the semantics.
- Every manifest in the repository is a vector or an example; none is an issued assessment.

## Reconsider when

- A real signing profile is reviewed (C4) and needs more in the signed input than assessment, suite, algorithm and
  key.
- A second issuer or an independent verifier needs a different canonical form.
- W3 needs the semantic validation in the browser (port it from Rust against these vectors).
