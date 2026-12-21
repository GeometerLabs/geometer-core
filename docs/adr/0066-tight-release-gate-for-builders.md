# ADR-0066: A tight release gate for the builder release

Status: **accepted (9 November 2026), owner's decision.** No qualification case was run for this change and no gate's
status was edited; the next requalification, on the paid runner, runs after the open merges. What is left open is in
[Deferred](../Deferred.md) D88.

Status update, 11 November 2026: **the owner confirmed item 3.** The six cases (`R3-authorized-app`, `R4-authorized-gateway-parity`,
`R5-authorized-app-workloads`, `R13-guard-latency`, `R13-evidence-costs`, `R16-pq-costs`) stay on demand and out of
`required_cases`. The release notes name the consequence: R4 loses its only independent-class case (release runbook, section 7).

The owner, 9 November 2026: "Release test rerun on paid runner is fine. If possible try to optimise it, I don't want
unnecessary or redundant checks happening to delay it. Keeping release checks tight will ensure faster releases in
future."

## Context

The release gate is the requalification: the required cases of every gate claimed at `locally_verified` or beyond, which
`geo-qual check` fails on. On 9 November, after the workspace app left ([ADR-0065](0065-remove-workspace-app-releases-for-builders.md)),
there were 225 declared cases, 188 required and 179 in the gate (R12 and R19 are `implemented`, so their 9 required cases
never block `check`). The check reported 177 of them stale. What drove the time and the staleness, measured from the
evidence and the runner's records:

- **The local half dominated.** The Mac's recorded run was about 170 minutes for the local cases (150 of them gating). About
  90 of those minutes were release candidates being built again: on 29 October `R13-recovery` spent 60 of its 67 minutes
  building, `R13-two-installed-candidates` and `R13-installed-guard-prove` 12 each, and each script could build into a
  temporary folder of its own, because `local_shard.sh` set no shared `GEO_R13_WORK`. The previous candidate has a fixed
  ref, yet `ensure_candidates` rebuilt it each time the tree changed, and the current candidate was built under two markers.
- **The runner's plan under-used its VMs.** It aimed at an hour per VM and counted every case as at least 60 seconds, so
  short cases added phantom load. The last full run (`q-e1cf267`, 167 cases) took 45 minutes of task time on 4 VMs, of
  which `R11-inprocess-live` (29 minutes) and `R5-store-live` (26 minutes) were the longest single items.
- **`Cargo.lock` on 194 cases.** Any dependency change, a new workspace member and every release-number bump made almost
  every case stale. The hand-written input lists also missed crates their cases compile: the R18 gateway cases named only
  `apps/model-gateway`, which compiles geo-contracts, geo-models and geo-tls. With the lock gone, those lists alone would
  have been too narrow.
- **The same tests ran many times.** One contract-vector file ran under eight gates in three languages, and the purity
  script ran five times.
- **The default was the whole tree.** `qual.py plan` with no selector and `local_shard.sh` ran every placed case, including
  optional ones (Ollama smokes and never-required suites).

What a builder release needs (ADR-0065) and what protects it:

| Piece of the release | Protected by |
| --- | --- |
| Guard image: decisions, limits, approvals, recovery, provider TLS | R15 (17 cases), R16-guard-unchanged (Guard's whole suite), R13-guard-store-and-config-versions, R13-guard-supervision |
| `geo check` / `geo ci`, the engine crash test | R1 reference semantics, R2 to R9, R10 app services and assessments, R11 TLS and in-process agents |
| `geo-verify` and the evidence format | R1 contracts, R16 evidence, post-quantum and assessment cases, R13-verifier-linux, R16-assessment-verifier-linux |
| The installed `geo` tarballs | R13 (install, upgrade, recovery, licences, restart parity, no paid call, installed Guard and Prove), R2-installed-cli |
| The CI image | **no required case**: `R13-linux-image-ci` and `R13-linux-runner-refund` are optional and errored on their last run (D88) |
| The model gateway | R18-gateway-* |
| Fleet | not a release piece here: `apps/fleet` has its own tests and no qualification case |

## Decision

1. **The release gate is what `check` fails on, and it is now the default selection.** `qual.py plan`, `submit` and `local`
   and `local_shard.sh` with no selector select the required cases of gates at `locally_verified` or beyond. `--stale
   <check.json>` selects the gate's cases that a `geo-qual check --json` report does not pass (stale, definition changed, no
   evidence, or failing). `--cases`, `--gates` and `--all` name others. The gate goes from 179 to 142 cases.
2. **Merge copies.** A case leaves when every command it runs is also run, with the same or a wider selection, by a case
   that stays (a copy in a lower gate, or a broader case of the same gate), and its inputs are within that case's. A script
   checked each merge. 36 cases go: the contract triplets of R5, R6, R7, R8, R9, R15, R16 and R19 and R4's four contract cases
   into `R1-codec-*` and `R1-bindings-generated`; four copies of the purity script into `R1-core-purity`;
   `R4-gateway-decoder` into `R4-inprocess-unit`; `R4-agent-discovery` into `R4-secret-redaction`; `R10-signin-link-guard`
   into `R10-app-services`; `R12-onboarding-frameworks` into `R12-onboarding-inference`. By ADR-0057's convention they leave
   the case files and `required_cases` together, each gate's gaps start with a dated line, and evidence stays.
   **Not merged:** a narrower case that names its own promise, even when a broader suite in another gate also runs it. R15's
   Guard cases are all inside `R16-guard-unchanged`'s run, but each is a separate promise about money or limits, and each
   costs seconds. Merging them would save almost nothing and lose the record of which promise failed.
3. **Move six to on demand** (out of `required_cases`, definitions kept, run when named): the owner's private-app cases
   (`R3-authorized-app`, `R4-authorized-gateway-parity`, `R5-authorized-app-workloads`, 23 minutes on the Mac; R3 and R5 keep
   an independent application on the runner, and R4 keeps the gateway on owned fixtures), and three measurements that assert
   no budget (`R13-guard-latency`, `R13-evidence-costs`, `R16-pq-costs`). `R13-explore-performance` stays: it asserts a
   baseline. Unlike the merges, this reduces what the gate checks: R4 loses its only independent-class case, and R3's evidence
   for tests that need services comes from the private app. The owner asked for a tight gate; these six are this ADR's
   choice, and each is one line in `required_cases` to put back.
4. **The features the owner decided to remove** (decision 34; D86 items 1 and 2): no case covers only those features, so none
   is retired for that reason. Their tests (`crates/geo-host/tests/authority.rs`, `trust.rs`, `certlink.rs`, `compare.rs`)
   are in no case today. The follow-on job that removes the local API rewrites the cases listed under "Consequences".
5. **Narrow the inputs.** A case now names the workspace crates it builds (`crates = [...]`) instead of listing `Cargo.lock`;
   165 cases changed. Beyond its own `inputs`, its digest covers:
   - a named crate's whole directory, and for every other crate of its closure `Cargo.toml`, `build.rs` and `src/`;
   - every file those sources embed with `include_str!`, `include_bytes!` or `#[path]`, wherever it lives;
   - what a crate declares in `[package.metadata.geo-qual]`: `inputs` its build script reads, `builds` crates its build script
     compiles (`geo-gateway-embed` builds `geo-gateway`), `opaque` embeds that are identity values only (`geo-host` records the
     digest of `Cargo.lock` in replay pins; no behaviour reads its contents);
   - `rust-toolchain.toml` and `.cargo/`;
   - one line per external package in the closure (name, version, source, checksum), the closure's member names, and the root
     `Cargo.toml` without the member list, the release number and the `[workspace.dependencies]` entries no crate of the closure
     uses.

   The closure follows `Cargo.lock`'s edges but only those the member's manifest declares for its position: a named crate's
   normal, build and dev dependencies, and normal and build dependencies for a crate reached from it. `geo-qual` refuses a
   case whose command builds a crate (`-p`) it does not name unless it keeps `Cargo.lock`, a case that names crates and lists
   `Cargo.lock`, a member with a build script and no declaration, and an embed it cannot read. A case without `crates` has
   exactly the digest it had. **Twelve cases keep the whole lock on purpose:** the ones about the release files
   (R13's installed, licence and Linux cases and `R16-assessment-verifier-linux`), and `R1-core-purity`, which reads
   `cargo metadata`. **The one loosening on purpose:** a release-number bump alone no longer makes an engine case stale. No test
   or fixture in the crates embeds the current number (checked by `git grep`), and the release-file cases keep the whole
   `Cargo.toml`, so they still go stale on a bump.
6. **Shorter runs.**
   - `R11-inprocess-live` splits into `R11-inprocess-live-owned` and `R11-inprocess-live-independent` (the script already took
     cell ids), so two VMs can share its 29 minutes. `R5-store-live` is one test function and stays whole (D88).
   - The planner aims at 20 minutes per VM up to the quota, and counts measured seconds plus 5 per case instead of a 60-second
     floor.
   - `rel.ensure_candidates` builds the current candidate once per source (one marker whatever the caller), and takes the
     previous one from `ensure_previous`, cached by its fixed ref. `local_shard.sh` exports a persistent
     `GEO_R13_WORK=.geometer/r13-work`.
   - Playwright leaves the runner image (D86 item 5). The image's tag is a hash of its Dockerfile, so **the next run first
     needs `qual.py image --yes`** (Cloud Build, about 15 minutes and $0.25).
   - `geo-qual list --digests` prints every case's current digest, which is how the numbers below were produced.

## Consequences

- **Cases.** 225 declared before, 190 after. Required 188 before, 147 after. In the release gate 179 before, 142 after: 36 merged, 6
  moved to on demand, 1 split into 2, none retired outright. Every other optional case was already outside the gate and is listed
  in the table below as on demand.
- **Time and cost, estimated from the evidence's recorded durations and the planner's dry run** (`qual.py plan`, no GCP call):

  | | Before | After |
  | --- | --- | --- |
  | Runner, the gate | 160 cases on 4 VMs; the last full run (167 cases) took 45 minutes of task time; plan estimate $0.71 | 129 cases on 4 VMs, about 37 minutes each; plan estimate $0.48 (worst case $1.40), plus about $0.25 for the one image rebuild |
  | The Mac, the gate | 19 cases, 150 minutes recorded, about 88 of them building candidates | 13 cases, about 45 to 60 minutes (about 40 more the first time on a machine, when the previous candidate is built) |
  | A whole requalification | about 4 hours run one after the other, as the runbook had it | about an hour, the runner and the Mac side by side |

  The runner's time hardly changes for the gate itself, because the merged cases each took seconds; what they saved was count and
  noise. The hour comes from the Mac and from running the two halves together.
- **Staleness on a typical change.** The digests of the 142 gate cases were recomputed with `geo-qual list --digests` after each
  edit below (made and restored in place); "before" applies the old input lists to the same changed paths. `R0-clean-build-without-donors`
  and `R0-no-donor-references` read the whole tree, so they go stale on every change, as they did.

| A change | Gate cases stale before (of 179) | After (of 142) |
| --- | --- | --- |
| a patch release of one external dependency used widely (serde_json) | 155 | 121 |
| a patch release of one narrow external dependency (rusqlite) | 155 | 93 |
| a patch release of a TLS-only dependency (rustls) | 155 | 94 |
| the release number (Cargo.toml and every workspace entry in Cargo.lock) | 155 | 14 |
| an edit in Guard's source (adapters/boundaries/guard/src/config.rs) | 34 | 59 |
| an edit in a Guard test (adapters/boundaries/guard/tests/limits.rs) | 34 | 33 |
| an edit in the model gateway (apps/model-gateway/src/lib.rs) | 7 | 7 |
| an edit in geo-verify (crates/geo-verify/src/lib.rs) | 42 | 93 |
| an edit in geo-host (crates/geo-host/src/lib.rs) | 66 | 63 |
| an edit in a release script (tools/release/rel.py) | 10 | 10 |

- **Everything is stale once.** Changing a case's definition or digest makes its evidence stale, so the next run is a full
  gate. Afterwards `--stale` runs what a change touches.
- **The hand-written lists were too narrow; now they are not.** A case goes stale when any crate it compiles changes, as it
  should. The price is in the table above: a dependency bump stales 93 to 121 gate cases instead of 155, and a release number 14
  instead of 155, but a source edit in a crate that `geo-host` or `geo-cli` compile stales more than before (Guard's source 59
  instead of 34, `geo-verify` 93 instead of 42). Those cases really do compile that code; before, they just did not say so.
- **Two known failures.** The latest evidence of `R13-recovery` and `R0-clean-build-without-donors` is a failure, not staleness.
  The next run will report them unless they are fixed first (D88).
- **The local-API dependents, for the follow-on job** (removing the local API, `geo open` and `geo app worker`, D86 item 1):
  `R10-app-services` (`--test server`), `R10-assessment-host` (`--test assessment`), `R18-local-model-setup` (`--test
  model_setting`), `R13-two-installed-candidates`, `R13-recovery`, `R13-installed-restart-parity`, `R13-installed-guard-prove`,
  and, outside the gate, `R13-linux-runner-refund` and `R13-linux-image-ci`. Every case running `cargo test -p geo-host --lib`
  also compiles `open.rs`. Those cases (`R2-result-import`, `R4-inprocess-unit`, `R10-app-services`, `R13-store-and-ops-units`, and
  `R12-onboarding-inference` outside the gate) also carry up to 22 unit tests in the modules behind those features (`authority` 3, `launch` 1, `activity`
  6, `certificate` 4, `app::readiness` 6, `open` 2), which leave with whatever code goes; `R10-app-services` runs the readiness stages through
  `tests/app.rs` too.
- **Retired surfaces.** No case is retired outright: the 36 merged cases' checks still run in their survivors, and the six moved
  to on demand still run when named.

## Source and revisit

Measured from `qualification/evidence` manifests, the runner's records in `.geometer/gcp-runs` (`q-e1cf267`, `q-7bb7758`) and
`git grep`; each merge checked by a script comparing commands and inputs. Tests: `cargo test -p geo-qual` (25 pass, 9 of them new),
`tools/gcp/test_gcp.py` (33 pass, 4 new) and `qual.py plan` (a dry run: no GCP call). `geo-qual check` loads every case and reports
147 required verdicts: 132 changed definitions, 8 stale, 3 no evidence, 1 failing, 3 passing.

Revisit when: a release ships with the CI image and no required case for it (D88); the local API goes (the cases above are
rewritten in that commit); a builder's agent depends on a crate edit that a case does not name (add it to the case's `crates`).

## Every case

| Case | Decision | Protects | Why |
| --- | --- | --- | --- |
| `R4-agent-corpus-static` | on demand (was already not required) | outside the gate | independent agent corpus: a study, not a promise to builders |
| `R4-agent-corpus-explore` | on demand (was already not required) | outside the gate | independent agent corpus: a study, not a promise to builders |
| `R5-agent-corpus-workloads` | on demand (was already not required) | outside the gate | independent agent corpus: a study, not a promise to builders |
| `R4-agent-corpus-domain-explore` | on demand (was already not required) | outside the gate | independent agent corpus: a study, not a promise to builders |
| `R1-assessment-contract` | on demand (was already not required) | outside the gate | registered, never required; the required R1 and R16 cases cover the format |
| `R1-assessment-contract-typescript` | on demand (was already not required) | outside the gate | registered, never required; the required R1 and R16 cases cover the format |
| `R1-assessment-contract-python` | on demand (was already not required) | outside the gate | registered, never required; the required R1 and R16 cases cover the format |
| `R1-assessment-example` | on demand (was already not required) | outside the gate | registered, never required; the required R1 and R16 cases cover the format |
| `R10-assessment-host` | keep | `geo ci` and signatures | signed assessment reports from `geo ci --assessment` |
| `R10-assessment-cli` | keep | `geo ci` and signatures | signed assessment reports from `geo ci --assessment` |
| `R10-assessment-live` | keep | `geo ci` and signatures | signed assessment reports from `geo ci --assessment` |
| `R16-assessment-verifier` | keep | evidence format and signatures | the signed record `geo-verify` checks |
| `R16-assessment-verifier-linux` | keep | `geo-verify` and signatures | the static Linux verifier agrees with the macOS verifier on assessments |
| `D1-suggestion-contract` | on demand (was already not required) | outside the gate | the advisory-suggestion experiment (ADR-0045), not a shipped surface |
| `D1-suggestion-acceptance` | on demand (was already not required) | outside the gate | the advisory-suggestion experiment (ADR-0045), not a shipped surface |
| `D1-measurement-harness` | on demand (was already not required) | outside the gate | the advisory-suggestion experiment (ADR-0045), not a shipped surface |
| `R10-signin-link-guard` | merge | same as survivor | same tests run in `R10-app-services` |
| `R13-verifier-linux` | keep | `geo-verify` | the static Linux `geo-verify` a shop's export is checked with |
| `R13-support-matrix` | keep | installed distribution | the support matrix agrees with the evidence |
| `R16-evidence-durable-append` | keep | evidence format and signatures | the signed record `geo-verify` checks |
| `R16-evidence-encryption-and-custody` | keep | evidence format and signatures | the signed record `geo-verify` checks |
| `R16-evidence-reader-access` | keep | evidence format and signatures | the signed record `geo-verify` checks |
| `R16-evidence-retention` | keep | evidence format and signatures | the signed record `geo-verify` checks |
| `R16-evidence-second-location` | keep | evidence format and signatures | the signed record `geo-verify` checks |
| `R16-incident-history-import` | keep | evidence format and signatures | the signed record `geo-verify` checks |
| `R16-otlp-collector` | keep | evidence format and signatures | the signed record `geo-verify` checks |
| `R13-evidence-costs` | on demand | engine or measurement | a measurement on the Mac whose numbers are written up in Explanation; it asserts no budget |
| `R15-ops-fail-policy` | keep | Guard (money and limits) | a Guard promise with its own test file; kept although R16-guard-unchanged also runs it |
| `R13-guard-store-and-config-versions` | keep | installed distribution | store durability and format versions |
| `R13-guard-supervision` | keep | Guard | supervisor and `geo guard` CLI |
| `R13-guard-latency` | on demand | engine or measurement | a measurement on the Mac (asserts only that calls answer 200); the numbers are written up in qualification/perf, and a shop's server is not this machine |
| `R13-guard-deploy-files` | on demand (was already not required) | outside the gate | Compose and Kubernetes deploy files; never run yet |
| `R15-prod-protocols` | on demand (was already not required) | outside the gate | Guard on Postgres with several replicas (ADR-0052): not how a shop's single server runs; never run yet |
| `R15-prod-streams` | on demand (was already not required) | outside the gate | Guard on Postgres with several replicas (ADR-0052): not how a shop's single server runs; never run yet |
| `R15-provider-tls` | keep | Guard (money and limits) | a Guard promise with its own test file; kept although R16-guard-unchanged also runs it |
| `R15-provider-semantics` | keep | Guard (money and limits) | a Guard promise with its own test file; kept although R16-guard-unchanged also runs it |
| `R15-tool-pins-and-unlisted` | keep | Guard (money and limits) | a Guard promise with its own test file; kept although R16-guard-unchanged also runs it |
| `R15-provider-real-test-mode` | on demand (was already not required) | outside the gate | needs the owner's own Stripe test key |
| `R15-review-authority` | keep | Guard (money and limits) | a Guard promise with its own test file; kept although R16-guard-unchanged also runs it |
| `R15-review-host-and-cli` | on demand (15 Nov addendum) | Guard (review lifecycle) | its command is word for word `R15-host-and-cli`'s, which stays and carries Q58 |
| `R15-pg-call-path` | on demand (was already not required) | outside the gate | Guard on Postgres with several replicas (ADR-0052): not how a shop's single server runs; never run yet |
| `R15-pg-whole-suite` | on demand (was already not required) | outside the gate | Guard on Postgres with several replicas (ADR-0052): not how a shop's single server runs; never run yet |
| `R15-leases-fencing` | on demand (was already not required) | outside the gate | Guard on Postgres with several replicas (ADR-0052): not how a shop's single server runs; never run yet |
| `R15-prod-evidence-outbox` | on demand (was already not required) | outside the gate | Guard on Postgres with several replicas (ADR-0052): not how a shop's single server runs; never run yet |
| `R15-prod-race` | on demand (was already not required) | outside the gate | Guard on Postgres with several replicas (ADR-0052): not how a shop's single server runs; never run yet |
| `R15-prod-store-outage` | on demand (was already not required) | outside the gate | Guard on Postgres with several replicas (ADR-0052): not how a shop's single server runs; never run yet |
| `R4-inprocess-hooks` | keep | engine crash test | in-process hooks of framework agents |
| `R4-inprocess-unit` | keep | engine crash test | gateway, inference and in-process tool world; takes over R4-gateway-decoder |
| `R11-inprocess-live` | split | engine crash test | into `R11-inprocess-live-owned` and `-independent`, so two VMs share its 29 minutes |
| `R13-linux-containers` | on demand (was already not required) | outside the gate | the Linux and CI-image path: a release piece with no required case; errored on the runner (D88) |
| `R13-linux-runner-refund` | on demand (was already not required) | outside the gate | the Linux and CI-image path: a release piece with no required case; errored on the runner (D88) |
| `R13-linux-image-ci` | on demand (was already not required) | outside the gate | the Linux and CI-image path: a release piece with no required case; errored on the runner (D88) |
| `R12-onboarding-inference` | keep, outside the gate | engine | gate is below `locally_verified`, so it does not block `check` (not in the release gate) |
| `R12-onboarding-frameworks` | merge | same as survivor | same tests run in `R12-onboarding-inference` |
| `R12-fidelity-unit` | keep, outside the gate | engine | gate is below `locally_verified`, so it does not block `check` (not in the release gate) |
| `R16-pq-suite-vectors` | keep | evidence format and signatures | the signed record `geo-verify` checks |
| `R16-pq-old-bytes` | keep | evidence format and signatures | the signed record `geo-verify` checks |
| `R16-pq-profiles-and-attacks` | keep | evidence format and signatures | the signed record `geo-verify` checks |
| `R16-pq-key-lifecycle` | keep | evidence format and signatures | the signed record `geo-verify` checks |
| `R16-pq-costs` | on demand | engine or measurement | a measurement on the Mac whose numbers are written up in Explanation; it asserts no budget |
| `R16-pq-assessment-signatures` | keep | evidence format and signatures | the signed record `geo-verify` checks |
| `R0-gate-checker` | keep | foundations | the gate checker itself: forged, tampered or stale evidence cannot pass |
| `R0-clean-build-without-donors` | keep, runs on the runner since 15 Nov (addendum) | foundations | a clean checkout builds and tests with no donor visible (latest run failed: fix before the release) |
| `R0-no-donor-references` | keep | foundations | no donor reference in the tree (licence hygiene) |
| `R0-donor-recovery` | keep | foundations | donor archives still verify (provenance) |
| `R0-corpus-pins` | keep | foundations | the independent repositories used by R2, R3, R5 are the pinned ones |
| `R0-sandbox-probe` | keep | foundations | the container isolation the engine relies on behaves as measured |
| `R1-codec-rust` | keep | evidence format | the contract codec in this language; takes over the per-gate copies |
| `R1-codec-typescript` | keep | evidence format | the contract codec in this language; takes over the per-gate copies |
| `R1-codec-python` | keep | evidence format | the contract codec in this language; takes over the per-gate copies |
| `R1-bindings-generated` | keep | evidence format | generated Rust, TypeScript and Python bindings match the schemas |
| `R1-artifact-store` | keep | evidence format | content-addressed store and crash safety |
| `R1-reference-semantics` | keep | engine crash test | the reference semantics every search result is compared with |
| `R1-core-purity` | keep | evidence format | core crates stay free of runtimes and providers; takes over four copies |
| `R10-app-services` | keep | CLI and `geo ci` | check lifecycle and CI outcome mapping; takes over R10-signin-link-guard; its `--test server` part goes with the local API (follow-on) |
| `R11-tls-unit` | keep | engine crash test | TLS tool endpoints in the sandbox |
| `R11-tls-live-clients` | keep | engine crash test | TLS tool endpoints in the sandbox |
| `R13-store-and-ops-units` | keep | installed distribution | store durability and format versions |
| `R13-two-installed-candidates` | keep | installed distribution | install, upgrade from the previous candidate, roll back |
| `R13-recovery` | keep | installed distribution | disk full, killed worker, cancel, corruption, missing Docker (latest run failed: fix before the release) |
| `R13-licenses-notices-sbom` | keep, runs on the runner since 15 Nov (addendum) | installed distribution | notices and SBOMs of the files shipped |
| `R13-installed-restart-parity` | keep | installed distribution | restart parity (new in ADR-0065; drives the local API, follow-on) |
| `R13-no-model-no-paid-service` | keep | installed distribution and money | the installed `geo` makes no model or paid call by default |
| `R13-installed-guard-prove` | keep | Guard and signatures | the installed Guard decides, and its evidence verifies with the separate `geo-verify` |
| `R13-explore-performance` | keep | engine crash test | explore stays within the recorded timing budget (asserts a baseline) |
| `R15-guard-contract` | merge | same as survivor | same tests run in `R1-bindings-generated + R1-codec-rust` |
| `R15-guard-contract-typescript` | merge | same as survivor | same tests run in `R1-codec-typescript` |
| `R15-guard-contract-python` | merge | same as survivor | same tests run in `R1-codec-python` |
| `R15-bundle-activation` | keep | Guard (money and limits) | a Guard promise with its own test file; kept although R16-guard-unchanged also runs it |
| `R15-shadow-vs-enforce` | keep | Guard (money and limits) | a Guard promise with its own test file; kept although R16-guard-unchanged also runs it |
| `R15-approvals` | keep | Guard (money and limits) | a Guard promise with its own test file; kept although R16-guard-unchanged also runs it |
| `R15-scoped-limits` | keep | Guard (money and limits) | a Guard promise with its own test file; kept although R16-guard-unchanged also runs it |
| `R15-recovery` | keep | Guard (money and limits) | a Guard promise with its own test file; kept although R16-guard-unchanged also runs it |
| `R15-bypass` | keep | Guard (money and limits) | a Guard promise with its own test file; kept although R16-guard-unchanged also runs it |
| `R15-operations` | keep | Guard (money and limits) | a Guard promise with its own test file; kept although R16-guard-unchanged also runs it |
| `R15-fail-policy` | keep | Guard (money and limits) | a Guard promise with its own test file; kept although R16-guard-unchanged also runs it |
| `R15-mcp-transport` | keep | Guard (money and limits) | a Guard promise with its own test file; kept although R16-guard-unchanged also runs it |
| `R15-live-agents` | keep | Guard (money and limits) | a Guard promise with its own test file; kept although R16-guard-unchanged also runs it |
| `R15-host-and-cli` | keep | Guard (money and limits) | a Guard promise with its own test file; kept although R16-guard-unchanged also runs it |
| `R15-mcp-guard-wrapper` | on demand (was already not required) | outside the gate | `geo mcp` Guard wrapper; never run yet |
| `R16-prove-contract` | merge | same as survivor | same tests run in `R1-bindings-generated + R1-codec-rust` |
| `R16-prove-contract-typescript` | merge | same as survivor | same tests run in `R1-codec-typescript` |
| `R16-prove-contract-python` | merge | same as survivor | same tests run in `R1-codec-python` |
| `R16-verifier-purity` | merge | same as survivor | same tests run in `R1-core-purity` |
| `R16-tamper-detection` | keep | evidence format and signatures | the signed record `geo-verify` checks |
| `R16-keys-and-privacy` | keep | evidence format and signatures | the signed record `geo-verify` checks |
| `R16-effect-separation` | keep | evidence format and signatures | the signed record `geo-verify` checks |
| `R16-guard-unchanged` | keep | evidence format and signatures | the signed record `geo-verify` checks |
| `R16-host-and-incident-import` | keep | evidence format and signatures | the signed record `geo-verify` checks |
| `R16-cli-and-standalone-verifier` | keep | evidence format and signatures | the signed record `geo-verify` checks |
| `R16-incident-live` | keep | evidence format and signatures | the signed record `geo-verify` checks |
| `R18-check-baseline-core-host-cli` | keep | model choice | free and hosted model settings and the agent-model check |
| `R18-live-check-real-baseline` | keep | model choice | free and hosted model settings and the agent-model check |
| `R18-live-check-hosted-baseline` | keep | model choice | free and hosted model settings and the agent-model check |
| `R18-check-qwen3-baseline-smoke` | on demand (was already not required) | outside the gate | a local model on this Mac; model answers vary, optional |
| `R18-gateway-entitlement` | keep | model gateway | the paid model gateway's entitlement, privacy and TLS |
| `R18-gateway-privacy` | keep | model gateway | the paid model gateway's entitlement, privacy and TLS |
| `R18-gateway-upstream-tls-admin` | keep | model gateway | the paid model gateway's entitlement, privacy and TLS |
| `R18-gateway-client-e2e` | keep | model gateway | the paid model gateway's entitlement, privacy and TLS |
| `R18-provider-openai-boundary` | keep | model choice | free and hosted model settings and the agent-model check |
| `R18-replay-unversioned-models` | keep | model choice | free and hosted model settings and the agent-model check |
| `R18-provider-host-cli` | keep | model choice | free and hosted model settings and the agent-model check |
| `R18-provider-openai-qwen3-smoke` | on demand (was already not required) | outside the gate | a local model on this Mac; model answers vary, optional |
| `R18-setting-store-and-cli` | keep | model choice | free and hosted model settings and the agent-model check |
| `R18-local-model-setup` | keep | model choice | free and hosted model settings and the agent-model check |
| `R18-setting-real-ollama-detect` | on demand (was already not required) | outside the gate | a local model on this Mac; model answers vary, optional |
| `R19-stability-contract` | merge | same as survivor | same tests run in `R1-bindings-generated + R1-codec-rust` |
| `R19-stability-contract-typescript` | merge | same as survivor | same tests run in `R1-codec-typescript` |
| `R19-stability-contract-python` | merge | same as survivor | same tests run in `R1-codec-python` |
| `R19-commitments-authority` | keep, outside the gate | engine | gate is below `locally_verified`, so it does not block `check` (not in the release gate) |
| `R19-stability-host-cli` | keep, outside the gate | engine | gate is below `locally_verified`, so it does not block `check` (not in the release gate) |
| `R19-live-stability-refund` | keep, outside the gate | engine | gate is below `locally_verified`, so it does not block `check` (not in the release gate) |
| `R19-stability-qwen3-smoke` | on demand (was already not required) | outside the gate | a local model on this Mac; model answers vary, optional |
| `R2-discovery` | keep | engine crash test | discovery, sandbox lifecycle and result import that `geo check` starts from |
| `R2-result-import` | keep | engine crash test | discovery, sandbox lifecycle and result import that `geo check` starts from |
| `R2-live-sandbox` | keep | engine crash test | discovery, sandbox lifecycle and result import that `geo check` starts from |
| `R2-installed-cli` | keep | engine crash test | discovery, sandbox lifecycle and result import that `geo check` starts from |
| `R2-independent-repos` | keep | engine crash test | discovery, sandbox lifecycle and result import that `geo check` starts from |
| `R3-plan` | keep | engine crash test | repeatable multi-service environments `geo check` provisions |
| `R3-env-runtime` | keep | engine crash test | repeatable multi-service environments `geo check` provisions |
| `R3-env-cli` | keep | engine crash test | repeatable multi-service environments `geo check` provisions |
| `R3-voting-app` | keep | engine crash test | repeatable multi-service environments `geo check` provisions |
| `R3-authorized-app` | on demand | engine or measurement | the owner's private ticket-booking app (NestJS and Prisma), run in place on the Mac (17 min); builders' agents are not such apps, and R3 keeps an independent multi-service app on the runner (R3-voting-app) |
| `R4-context-compat` | merge | same as survivor | same tests run in `R1-codec-rust` |
| `R4-intent-identity` | merge | same as survivor | same tests run in `R1-codec-rust` |
| `R4-contracts-typescript` | merge | same as survivor | same tests run in `R1-codec-typescript` |
| `R4-contracts-python` | merge | same as survivor | same tests run in `R1-codec-python` |
| `R4-rule-binding` | keep | Guard and engine | rules bind per mode and are decided by one function for Explore and Guard |
| `R4-secret-redaction` | keep | engine crash test | inline credentials become references before a plan is recorded; takes over R4-agent-discovery |
| `R4-endpoint-policy` | keep | engine crash test | the tool world's endpoint policy |
| `R4-gateway-decoder` | merge | same as survivor | same tests run in `R4-inprocess-unit` |
| `R4-gateway-live` | keep | engine crash test | the tool gateway and explore, live against fixture agents |
| `R4-authorized-gateway-parity` | on demand | engine or measurement | the same private app (6 min); R4 keeps the gateway on owned fixtures (R4-gateway-live, R4-agent-live) |
| `R4-agent-discovery` | merge | same as survivor | same tests run in `R4-secret-redaction` |
| `R4-agent-live` | keep | engine crash test | the tool gateway and explore, live against fixture agents |
| `R4-explore-cli` | keep | engine crash test | the tool gateway and explore, live against fixture agents |
| `R5-workload-contract` | merge | same as survivor | same tests run in `R1-codec-rust` |
| `R5-workload-contract-typescript` | merge | same as survivor | same tests run in `R1-codec-typescript` |
| `R5-workload-contract-python` | merge | same as survivor | same tests run in `R1-codec-python` |
| `R5-workload-core` | keep | engine crash test | workloads and composition behind `geo check` |
| `R5-gateway-support` | keep | engine crash test | workloads and composition behind `geo check` |
| `R5-session-promotion` | keep | engine crash test | workloads and composition behind `geo check` |
| `R5-store-live` | keep | engine crash test | workloads and composition behind `geo check` |
| `R5-voting-app` | keep | engine crash test | workloads and composition behind `geo check` |
| `R5-authorized-app-workloads` | on demand | engine or measurement | the same private app; R5 keeps an independent app on the runner (R5-voting-app) |
| `R6-search-contract` | merge | same as survivor | same tests run in `R1-codec-rust` |
| `R6-search-contract-typescript` | merge | same as survivor | same tests run in `R1-codec-typescript` |
| `R6-search-contract-python` | merge | same as survivor | same tests run in `R1-codec-python` |
| `R6-search-purity` | merge | same as survivor | same tests run in `R1-core-purity` |
| `R6-reference-parity` | keep | engine crash test | controlled exploration and its reductions |
| `R6-conservative-dependence` | keep | engine crash test | controlled exploration and its reductions |
| `R6-adapter-conformance` | keep | engine crash test | controlled exploration and its reductions |
| `R6-frontier-and-reach` | keep | engine crash test | controlled exploration and its reductions |
| `R6-gateway-controlled` | keep | engine crash test | controlled exploration and its reductions |
| `R6-go-probe` | keep | engine crash test | controlled exploration and its reductions |
| `R6-live-contention` | keep | engine crash test | controlled exploration and its reductions |
| `R6-live-mixed-services` | keep | engine crash test | controlled exploration and its reductions |
| `R6-live-conformance` | keep | engine crash test | controlled exploration and its reductions |
| `R6-live-adapter` | keep | engine crash test | controlled exploration and its reductions |
| `R7-fault-contract` | merge | same as survivor | same tests run in `R1-codec-rust` |
| `R7-fault-contract-typescript` | merge | same as survivor | same tests run in `R1-codec-typescript` |
| `R7-fault-contract-python` | merge | same as survivor | same tests run in `R1-codec-python` |
| `R7-core-purity` | merge | same as survivor | same tests run in `R1-core-purity` |
| `R7-reference-faults` | keep | engine crash test | fault and timer exploration: lost replies, retries, stale workers (the refund bugs builders are promised) |
| `R7-fault-parity` | keep | engine crash test | fault and timer exploration: lost replies, retries, stale workers (the refund bugs builders are promised) |
| `R7-exit-scenarios` | keep | engine crash test | fault and timer exploration: lost replies, retries, stale workers (the refund bugs builders are promised) |
| `R7-hostile-content` | keep | engine crash test | fault and timer exploration: lost replies, retries, stale workers (the refund bugs builders are promised) |
| `R7-logical-effect-counts` | keep | engine crash test | fault and timer exploration: lost replies, retries, stale workers (the refund bugs builders are promised) |
| `R7-live-lost-ack` | keep | engine crash test | fault and timer exploration: lost replies, retries, stale workers (the refund bugs builders are promised) |
| `R7-live-refund-shipment` | keep | engine crash test | fault and timer exploration: lost replies, retries, stale workers (the refund bugs builders are promised) |
| `R7-live-repeated-message` | keep | engine crash test | fault and timer exploration: lost replies, retries, stale workers (the refund bugs builders are promised) |
| `R7-live-expired-approval` | keep | engine crash test | fault and timer exploration: lost replies, retries, stale workers (the refund bugs builders are promised) |
| `R7-live-stale-worker` | keep | engine crash test | fault and timer exploration: lost replies, retries, stale workers (the refund bugs builders are promised) |
| `R7-live-lost-request` | on demand (was already not required) | outside the gate | fault classes beyond R7's exit: real, slower, not required |
| `R7-live-partial-effect` | on demand (was already not required) | outside the gate | fault classes beyond R7's exit: real, slower, not required |
| `R7-live-crash-restart` | on demand (was already not required) | outside the gate | fault classes beyond R7's exit: real, slower, not required |
| `R7-live-broker-redelivery` | on demand (was already not required) | outside the gate | fault classes beyond R7's exit: real, slower, not required |
| `R7-live-fault-reductions` | on demand (was already not required) | outside the gate | fault classes beyond R7's exit: real, slower, not required |
| `R7-fault-gateway` | on demand (was already not required) | outside the gate | fault classes beyond R7's exit: real, slower, not required |
| `R8-rule-contracts-rust` | merge | same as survivor | same tests run in `R1-codec-rust` |
| `R8-rule-contracts-typescript` | merge | same as survivor | same tests run in `R1-codec-typescript` |
| `R8-rule-contracts-python` | merge | same as survivor | same tests run in `R1-codec-python` |
| `R8-rule-pipeline` | on demand (15 Nov addendum) | engine crash test | its two commands are `R4-rule-binding`'s and `R1-reference-semantics`', which stay |
| `R8-rules-cli` | keep | engine crash test | rule pipeline and candidate rules |
| `R8-model-proposals` | keep | engine crash test | rule pipeline and candidate rules |
| `R8-false-positive-controls` | keep | engine crash test | rule pipeline and candidate rules |
| `R8-model-local-measure` | on demand (was already not required) | outside the gate | a local model on this Mac; model answers vary, optional |
| `R8-live-state` | keep | engine crash test | rule pipeline and candidate rules |
| `R9-replay-contracts-rust` | merge | same as survivor | same tests run in `R1-codec-rust` |
| `R9-replay-contracts-typescript` | merge | same as survivor | same tests run in `R1-codec-typescript` |
| `R9-replay-contracts-python` | merge | same as survivor | same tests run in `R1-codec-python` |
| `R9-replay-purity` | merge | same as survivor | same tests run in `R1-core-purity` |
| `R9-shrink` | keep | engine crash test | shrink, replay and fix verification (`geo replay`, a kept check) |
| `R9-portable-replay` | keep | engine crash test | shrink, replay and fix verification (`geo replay`, a kept check) |
| `R9-fix-verification` | keep | engine crash test | shrink, replay and fix verification (`geo replay`, a kept check) |
| `R9-model-upgrade` | keep | engine crash test | shrink, replay and fix verification (`geo replay`, a kept check) |
| `R9-shrink-flake-policy` | keep | engine crash test | shrink, replay and fix verification (`geo replay`, a kept check) |
| `R9-allowed-rejection` | keep | engine crash test | shrink, replay and fix verification (`geo replay`, a kept check) |
| `R9-seeded-neighbourhood` | keep | engine crash test | shrink, replay and fix verification (`geo replay`, a kept check) |
| `R9-host-pins` | keep | engine crash test | shrink, replay and fix verification (`geo replay`, a kept check) |
| `R9-live-lost-ack` | keep | engine crash test | shrink, replay and fix verification (`geo replay`, a kept check) |
| `R9-live-contention-shrink` | keep | engine crash test | shrink, replay and fix verification (`geo replay`, a kept check) |
| `R9-live-model-upgrade` | keep | engine crash test | shrink, replay and fix verification (`geo replay`, a kept check) |
| `R9-model-upgrade-boundary` | keep | engine crash test | shrink, replay and fix verification (`geo replay`, a kept check) |
| `R9-model-upgrade-qwen3-smoke` | on demand (was already not required) | outside the gate | a local model on this Mac; model answers vary, optional |


## Addendum, 15 November 2026: a faster release

The owner, 15 November 2026: "Can we make this release process faster, right now it takes 6 hours in total" and "fix the rest, if the
test process is not absolutely necessary, you should prune it too". The owner had also asked Google to raise the runner project's
CPUS_ALL_REGIONS quota to 40, so the plan assumes four runner VMs at a time.

**Where the six hours of the 14 to 15 November release went** (the owner's account at the time, with the case times below taken from the evidence manifests): the GCP gate about 2.5 hours and a rerun of
1.5 hours, one VM at a time because of the quota; fix-and-rerun loops about 1.5 hours (flaky tests and staleness after each fix); the
local shard about 30 minutes a run, four runs; the Docker proof about 65 minutes, three runs; the release binaries about 40 minutes per
architecture, one after the other on the Mac; waits for the machine lock. The version bump came after the gate and made the R13
release-file cases stale again. The measured case times show that pruning cases is **not** where the time is: the 142 gate cases
add up to about 125 minutes of recorded run time on the runner and 22 minutes on the Mac (13 cases), so four VMs finish the runner's half in about 35
minutes. The saving is in the order of the work, the quota, fewer reruns and the build of the binaries.

**What was changed** (details in the release runbook): a version check that refuses a release requalification before the bump
(`version_guard.py`, `qual.py submit --release`, `local_shard.sh --release`); `tools/release/precheck.sh`, a quarter of an hour on
what failed most; the Linux release binaries built on two runner VMs in parallel (`qual.py release-build`); four VMs by default;
a release-window rule for the Mac; the Docker proof's default shop sizes 1, 5 and 10 (agents repository).

**Cases changed** (definitions kept; each is one line in `required_cases` to put back):

| Case | Change | Why it is not needed at release | Which case still covers it | Time saved |
| --- | --- | --- | --- | --- |
| `R15-review-host-and-cli` | on demand | its run command is character for character `R15-host-and-cli`'s (`cargo build -q -p geo-guard`, `cargo test -p geo-host --test guard`, `cargo test -p geo-cli --test guard_cli`); its inputs sit inside the survivor's | `R15-host-and-cli` (scenarios Q57, Q58, Q62: Q58 is the one this case alone named) | about 0.8 minute of VM time, less than a minute of the run's length |
| `R8-rule-pipeline` | on demand | its two commands, `cargo test -p geo-rules` and `cargo test -p geo-reference`, are the commands of `R4-rule-binding` and `R1-reference-semantics`, in gates below it (ADR-0066's rule: the lower-gate copy stays); its two fixture inputs (`r5/store/db`, `r5/store/api/openapi.json`, which `geo-rules`'s `propose.rs` reads at run time) were added to `R4-rule-binding`'s inputs, so a fixture edit still stales a required case | `R4-rule-binding`, `R1-reference-semantics` (the scenarios Q23 to Q27 it named are exercised by the same tests) | about 0.1 minute |
| `R0-clean-build-without-donors` | moved from the Mac to the runner | not removed: a `git archive` unpacked on a VM is the strongest clean copy there is (no donor, no sibling folder, only tracked files), and the case's script copies `git ls-files` into a fresh folder either way | the case itself, on the runner | about 5 minutes less on the Mac, which is the throttled half; costs a VM about 8 |
| `R13-licenses-notices-sbom` | moved from the Mac to the runner | not removed: `about.toml` and `deny.toml` list all three shipped targets, so nothing needs macOS; the three tools are in the runner image now (it is needed there for building the binaries) | the case itself, on the runner | about 0.3 minute plus the first-run tool compile on the Mac |

The full count: the gate goes from 142 to 140 cases; the runner keeps 129 (two came, two left) and the Mac goes from 13 to 11. **First-run
risk:** the two moved cases have not run on the runner yet; if either fails there for a reason of the platform, put its line back under
`[local]` in `tools/gcp/case_placement.toml`.

**Not changed, and why** (each was considered against "never drop the only check of a money, limit, approval, licence or recovery
property"):
- The other R15 Guard cases (`R15-shadow-vs-enforce`, `-approvals`, `-scoped-limits`, `-bypass`, `-operations`, `-fail-policy`,
  `-mcp-transport`, `-live-agents`, `-provider-tls`, `-tool-pins-and-unlisted`, `-review-authority`, `-ops-fail-policy`) are all run by
  `R16-guard-unchanged`, the Guard's whole suite, and `-approvals` is inside `-review-authority`. They stay: each is a separate promise
  about money, limits or approvals, ADR-0066 decided so, and each takes **0.0 to 0.1 minute** (their binaries are built once for the
  whole task), so dropping them would save nothing measurable. `R15-recovery` and `R15-provider-semantics` run with the `test-hooks`
  feature, which `R16-guard-unchanged` does not, so they are the only check of what they run.
- `R13-recovery`, `R13-two-installed-candidates`, `R13-installed-guard-prove`, `R13-no-model-no-paid-service`, `R13-installed-restart-parity`:
  the only checks of recovery, upgrade and rollback, the installed Guard, the free path and record parity on the installed candidate.
- The local API, the workspace app and the shelved items leave no required case to retire: ADR-0069's follow-on removed their tests with
  the code, and every remaining "local API" or "Desktop" in a required case's title is a historical note (checked with a script over all
  147 required markings).

**For the owner to decide** (not done; all are on demand by one line in `required_cases`; the three largest cases that are not about
money, limits, approvals, licences or recovery, listed because they are large, not because keeping them is likely wrong):

| Case | What it checks (from its definition) | Possible change | What still covers the property, and the cost of dropping it | Time saved (VM minutes; about a quarter of it in the run's length) |
| --- | --- | --- | --- | --- |
| `R11-inprocess-live-independent` | two agents we did not write (`openai-cs-agents-demo`, Mastra's refund agent) with in-process tools, live with zero configuration: tools observed through the hooks, nothing claimed beyond what was observed | on demand | `R11-inprocess-live-owned` runs the same script and hooks on two agents of ours; `R4-inprocess-hooks`, `R4-inprocess-unit`. Dropping it means a release no longer re-proves the shims on third-party agents (ADR-0066 split it in two so two VMs share the time and did not question it) | 13.7 |
| `R2-independent-repos` | geo's discovery and imported results on independently maintained repositories in Go, Python, C, a JVM project, a Go service and Node | on demand | `R2-live-sandbox` and `R2-installed-cli` (owned fixtures), `R3-voting-app` (an independent app). Dropping it means a release no longer re-checks the language breadth claim on others' repositories (ADR-0066 kept it) | 3.8 |
| `R13-explore-performance` | the mean trial is below 0.7 times and the evidence flush below 0.2 times the recorded baseline on the Mac, and the in-place reset negative controls hold | on demand | none for the baseline (it is the only one); the release Mac runs niced and in the background while the gate runs, which may make a timing assertion fail for reasons that are not a regression (not shown in the records: it passed on 14 November). Alternative: keep it and run it alone, with the machine idle | 2.9 on the Mac |

Taking the first two would shorten the run by about 4 minutes and the third the Mac's half by about 3.

**Release notes.** The known-limits sentence of the runbook's section 7 ("Six qualification cases run on demand") stays true as written:
the two cases above are exact copies, so nothing a builder is told changes.
