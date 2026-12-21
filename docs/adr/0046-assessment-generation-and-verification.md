# ADR-0046: Assessment reports: generation from finished checks, signed atomic issuance, explanation, export, verification and status

Status: accepted, 17 October 2026 (plan sections 10.2 and 10.3, work packages C2 and C3). It builds on
[ADR-0036](0036-assessment-certificates.md) (the C1 contract) and [ADR-0021](0021-prove-evidence-ledger.md) (the
evidence ledger, the key log and anchors).

It is implemented in:
- the "C2/C3 assessment bundles, verification and status" block at the end of
  [`contracts/schemas/core.toml`](../../contracts/schemas/core.toml);
- [`crates/geo-host/src/assessment`](../../crates/geo-host/src/assessment) (assembly, issuance, rendering, export, status
  and renewal);
- [`crates/geo-verify/src/assessment.rs`](../../crates/geo-verify/src/assessment.rs) (verification), and the
  `geo-verify assessment` subcommand;
- [`apps/cli/src/assessment.rs`](../../apps/cli/src/assessment.rs) (`geo assessment ...`) and `geo ci --assessment`;
- the workspace's "Assessment reports" screen,
  [`apps/web/src/screens/Reports.tsx`](../../apps/web/src/screens/Reports.tsx), served by
  [`crates/geo-host/src/open/assessment_routes.rs`](../../crates/geo-host/src/open/assessment_routes.rs).

The evidence is the R10 and R16 cases in [`assessments.toml`](../../qualification/cases/assessments.toml). The
explanation is in [Explanation §36](../Explanation.md#36-assessment-certificates) and the limits are in
[Deferred D39](../Deferred.md#d39--assessment-certificate-limits).

## Context

C1 fixed what an assessment is: a manifest with a content id, three separate axes, a list of signature entries and
append-only status events. Nothing produced, stored, explained, exported, signed, verified or tracked one. The plan
asks for these things in sections 10.2 and 10.3:

- a host service that uses only authorized, completed inputs;
- atomic, immutable and versioned storage;
- a readable explanation that cannot run evidence content;
- the same results in the CLI, the workspace, Desktop and CI;
- verification reported check by check, with a trust policy the reader chooses;
- a status lifecycle that never rewrites results;
- offline verification that says which status and anchors it used.

The evidence stream is adding a post-quantum suite to geo-evidence at the same time, so signing has to stay behind
the signature list.

## Decision

1. **Inputs come only from the finished check.** `assessment::assemble` reads what the check recorded:
   - the explore report as stored. Explore now records the exact rule versions with their bindings in every mode,
     what stood behind each tool and model, the discovered `ProjectRevision` and the declaration files' digests.
   - the findings, run records, observations, replays and fix checks in the store;
   - the evidence ledger entry that Explore makes for the run.

   It never re-reads the project's files, which may have changed. Only accepted rules (declared or reviewed) are
   assessed; suggested rules are counted in the notes. The outcome of each rule comes from `outcome_of_verdicts`
   over the valid runs. A rule whose explore binding was unsupported never gets a definite outcome. Whatever is
   missing becomes an unknown or an incomplete note, or makes the summary `unknown_or_incomplete`.

   Assembly refuses to issue, with a plain reason, in these cases:
   - the check is still running;
   - the check is in another project;
   - it did not explore agent tasks (a tests-only check has no rules);
   - its exploration record was removed by retention;
   - it lacks the revision or the budget, without which the subject or the scope cannot be stated.
2. **Secrets are scrubbed before signing.** Every free-text field is scrubbed before the id is computed, because
   signed, content-addressed bytes can only be "removed" later by a derivative. The scrubber is pattern-based: token
   prefixes, private-key blocks, bearer tokens, `password=`-style assignments and the values of secret-named
   environment variables. Provenance describes what was removed and never quotes it.
3. **Signing.** A report is signed at issuance with this computer's Prove key (`<home>/evidence/keys`), through one
   function that calls the new `Keys::sign(bytes)` in geo-evidence. The policy is
   `geo-assessment-policy/local-ed25519/1`, and the required suite is `geo-ed25519/1`.

   Because the policy is inside the id, it is decided before the id is computed. If the key is unavailable, the
   report is issued unsigned under `geo-assessment-policy/unsigned-local/1` and says so.

   The issuer is self-signed: its `name` and every verifier reason say it is not an independent issuer.
4. **Issuance is atomic, serialized, idempotent and versioned.**
   - Under a file lock (`<home>/assessments.lock`), every object is published to the content-addressed store first:
     the evidence payloads, the canonical `SystemAssessment`, the provenance and the two pages.
   - Then one SQLite transaction (`Store::commit_records`) writes everything else: the references that protect the
     objects from retention, the index row (namespace `assessments`), the signed `issued` status event, and a
     `superseded` event for the previous version of the same subject and rule set.
   - A failure before that transaction leaves nothing listed. Unreferenced objects are swept by the existing
     retention.
   - There is one report per check: creating again returns the same report, so every surface shows one id.
   - Records in these namespaces are immutable: `commit_records` refuses to overwrite them.
   - The store format is unchanged (no format 3), so an older build can still open the store after a rollback.
5. **Explanation.** HTML and Markdown are rendered once from the manifest at issuance and stored. The same manifest
   always renders the same bytes: no render time, fixed UTC, maps in key order.
   - **Order:** the rules come first, then the findings, the overall result, assumptions and limits, how to
     reproduce (`geo replay`, `geo verify ... --path` and links to the counterexample, runtime record and fix
     checks), what was assessed, the method, the evidence and how to check the report.
   - **Escaping:** every field is escaped (for Markdown, every inline-syntax character too).
   - **Links:** they go only to `evidence/<id with [A-Za-z0-9._-]>-<digest prefix>` and are never built from a
     manifest string.
   - **No script or loads:** the page declares `default-src 'none'`.
   - **No integrity or applicability claim:** the page never says it is verified or current; it says how to check.
   - **Workspace:** the page is offered only as a download with `Content-Security-Policy: sandbox` and is never
     rendered on the workspace's origin. `security_headers` keeps a handler's own policy.
   - **Model prose:** optional model-written prose is not built.
6. **Commands.**
   - `geo assessment create [CHECK | --path P]`, `list`, `show [--html|--markdown|--json]`,
     `export [--out D] [--include-private] [--public]`, `verify BUNDLE [--trust-key K | --trust-this-computer]`,
     `status [--out F]`, `withdraw`, `invalidate --because T...`, `forget ID EVIDENCE`, `renew` and `key --out F`.
   - The standalone verifier has `geo-verify assessment BUNDLE [--trust-key K]... [--key-log L] [--status S]
     [--anchor A]... [--pack P]... [--expect-revision D] [--expect-rule ID=D]... [--max-status-age SECONDS]
     [--require-current] [--json]`.
   - `geo-verify` exit codes: 0 when the report is unchanged and signed with a trusted key; 1 when something changed,
     a signature is wrong or an expectation failed; 3 when it is unsigned or no trusted key verifies it; 2 (only with
     `--require-current`) when it is verified but may no longer apply. Applicability is never folded in otherwise.
   - The pack form, `geo-verify PACK.json`, is unchanged.
7. **CI.** `geo ci --assessment DIR` creates the check's report, exports it (with no private evidence) and prints
   its id. The JSON report carries the result under `assessment`. If the report cannot be written, a run that would
   have exited 0 exits 3 and says why. A run that already fails keeps its code.
8. **Export.** An export is a folder:
   - `bundle.json` (`AssessmentBundle`) and `assessment.json`;
   - `report.html` and `report.md`, byte-identical to the stored pages;
   - `evidence/`;
   - `status.json`, a signed `AssessmentStatusReport` as of the export;
   - `issuer-key.json` and `issuer-key-log.jsonl`, both hints;
   - `README.txt`.

   It is saved under the Geometer home and never inside the project. Nothing is committed.

   Private payloads stay home unless `--include-private` is given, and a payload that looks like it holds a secret
   is withheld either way. Each withheld item is listed with its availability and reason.

   Exporting with `--public` is the publishing step, recorded as the person's `publish_assessment` lifecycle decision
   (M4, `crate::decisions`), the single record of that decision; nothing is sent anywhere. It makes a separate redacted
   derivative, once per original: artifact `redacted_derivative`, its own id,
   `derived_from` the original, and private payloads marked redacted. It is signed and indexed like any report. The
   original's bytes and row never change.
9. **Verification checks, each reported apart.** `geo_verify::assessment::verify` reports these checks separately:
   canonical form, content id, validation, signatures, subject binding, rule binding, evidence digests, required
   payloads, anchor coverage, status and expiry.
   - **Trust comes only from the reader:** the keys in the `AssessmentTrustPolicy`, a key log the reader supplies,
     and anchors and evidence packs the reader supplies. A key or key log inside the bundle is never trusted.
   - **Suites:** they are dispatched in one function (`verify_suite`). An unknown suite is unverifiable. A required
     suite with no signature makes the report invalid (stripped). A profile that requires two suites is never
     satisfied by one.
   - **Key changes:** rotation from a trusted key is followed through the reader's key log, while a recovered key is
     not. A key reported compromised makes its signatures invalid. A retired key is valid only for an issue time
     before the retirement, and that issue time is the issuer's own statement.
10. **Status is append-only and signed.** The events are `issued`, `superseded`, `invalidated` and `withdrawn`.
    - They are stored per report in `assessment-status` and signed over the new `AssessmentStatusSignatureInput`.
    - The issuer hands status out as an `AssessmentStatusReport`: the snapshot plus an `AssessmentStatusStatement`,
      signed and dated, that names the count and head of the chain.
    - Applicability is current only in two cases: a signed statement by a trusted key that is younger than the
      policy's maximum age (default one day), or status read directly from the reader's own store. A replayed old
      statement is therefore `status_unknown`. So is a cut chain under a newer statement, which also fails the status
      check, and so is status from another assessment.
    - Withdrawal, supersession and invalidation are definitive at any age, and results are never rewritten.
    - A changed project is reported at read time by `check_bindings` against its current revision; no event is
      needed.
    - Deleting evidence (`forget`) records the deletion and removes the bytes when nothing else names them. When the
      evidence was required, it also appends `invalidated (evidence_deleted)`.
    - Key revocation stays in the key log, and expiry comes from the claim; neither is a status event.
    - Online status lookup is the `StatusSource` trait, keyed by assessment id only. Its only implementation reads
      this computer's store, and nothing calls a network.
11. **Preservation renewal.** `renew` verifies the report now and stores that `AssessmentVerification`, a fresh
    signed status and an anchor of the evidence ledger. It records a signed, hash-linked `AssessmentRenewal` that
    links the report's evidence digests, the verification digest and integrity, and the new evidence.

    Renewal is refused when the report does not verify now: renewing cannot restore trust in an untrusted record. It
    never claims a signing time.
12. **Contract additions** (one block, C1 unchanged): `AssessmentBundle`, `AssessmentBundleFile`,
    `AssessmentPayloadAvailability`, `AssessmentProvenance`, `AssessmentTrustedKey`, `AssessmentTrustPolicy`,
    `AssessmentStatusSignatureInput`, `AssessmentStatusStatement`, `AssessmentStatusReport`, `AssessmentCheckKind`,
    `AssessmentCheckResult`, `AssessmentCheck`, `AssessmentVerification` and `AssessmentRenewal`.

    The domain tags are:
    - `geo-assessment-status-signature/1`;
    - `geo-assessment-status-statement/1`;
    - `geo-assessment-renewal/1`.

    The bundle format is `geometer.assessment-bundle` v1.

## Consequences

- One id per check across the CLI, the workspace, Desktop (the same web app over the same host) and CI.
- A reader on another machine needs only `geo-verify`, the folder and the issuer's key file, obtained from the
  issuer. The standalone Linux build gives the same verdicts, which is the same implementation on another platform,
  not independent verification.
- C4 adds a suite: one arm in `verify_suite`, a key format and a signing call next to `Keys::sign`. The bundle,
  manifest and status formats do not change.
- The evidence stream's custody changes meet assessments in one place, `assessment::sign_bytes`.
- Retention removes explore reports and runs, but a report keeps its own references to the evidence it cites. An
  evidence file that disappears anyway is shown as unavailable, never as present.

## Reconsider when

- A real issuer other than "this computer" exists (an organization key, an independent reviewer). The trust policy
  then needs issuer identities, not only keys.
- A status service is hosted. It must implement `StatusSource` keyed by id alone, and freshness must stay signed.
- Tests-only or workload checks need reports: they need a method kind and findings for non-rule results.
- The secret scrubber misses a real pattern. Add it, and consider an allowlist of exportable payload kinds.
