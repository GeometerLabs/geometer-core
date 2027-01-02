# Release runbook: a release for builders

A release is the set of pieces **builders** use to make, crash-test and run agents for shops. It is made by hand, from
the release Mac, with the owner's yes before anything becomes public. **There is no CI/CD**: no GitHub Actions workflow
builds, tests or publishes a release, and none is to be added (owner, 9 November 2026). Each step names its check.

Since 9 November 2026 ([ADR-0065](adr/0065-remove-workspace-app-releases-for-builders.md)) there is no Desktop app,
no disk image and no web workspace: builders' local interface is the agents repository's panel and its `geometer`
command. Earlier decisions: [ADR-0049](adr/0049-alpha-release-distribution.md) (the alpha distribution); how the
release tools work: [Explanation §49](Explanation.md#49-the-alpha-release-adr-0049); limits:
[Deferred D52](Deferred.md#d52--alpha-release-limits-adr-0049) and D86. `0.1.0-alpha.1` (24 October 2026) and
`0.1.0-alpha.2` (30 October) were made with the earlier version of this runbook, which also shipped the Desktop app.

## The way since 0.2.2: npm, the one-line installer and the images

This is the way of the releases since 26 December 2026. It gives one set of programs to every way to install: the npm packages, the files behind
`https://geometer.dev/install.sh` and the CI image hold the same `geo` and `geo-verify`, byte for byte. It runs no release gate. The rest of this
runbook is the way before that. Most of its scripts (`tools/release/build*.sh`, `tools/gcp`) are only in the archived monorepo.

1. **Version.** Set it in `docs/user/snippets/github-actions.yml` (`geo ci --snippet github` prints it, so do it only when step 7 follows) and in `Cargo.toml`, run `node packages/cli/scripts/sync-versions.mjs <V>` and `cargo update -w`, and commit. Never use a number again.
2. **Programs.** `packages/cli/scripts/release.sh build` builds `geo` and `geo-verify` for four platforms, puts the licences of the open-source
   parts beside them and tries them (about 15 minutes). It stops when a program names a folder of this Mac. The owner publishes them with `packages/cli/scripts/release.sh publish`, because npm asks for a second factor.
3. **Files.** `packages/cli/scripts/release.sh downloads ../release-out/<V>` packs the same programs with `geo-guard`, the bundle that `geo` checks when
   it starts, the licences and the parts lists (about 5 minutes; Docker has to run). It stops when the source of the programs changed after step 2.
4. **Check.** `tools/release/check-install.sh ../release-out/<V> ../release-out/<previous V>/release` installs, upgrades, goes back and uninstalls on this
   Mac and in Linux containers (about 2 minutes). Do not publish when a line says FAILED.
5. **Notes.** `geometer-releases/agents/releases/<V>.md`, and the version in that repository's README and issue forms.
6. **The owner's go**, then in this order, because the website points at the files of the GitHub release:
   - `gh release create v<V> --repo GeometerLabs/geometer --target main --draft` with the notes and the files of `release/`, download it back and check
     `SHA256SUMS`, then `gh release edit v<V> --repo GeometerLabs/geometer --draft=false --latest` (section 9.1).
   - In `public-web`: copy `site/install.sh` to `public/install.sh`, add the release with `scripts/add-release.mjs` (section 9.7), build and deploy
     `agents`, then `apex`. `tests/add-release.test.mjs` fails while the installer and the newest release differ.
   - The docs in `geometer-docs` that name the version: `install.md`, `introduction.md`, `alpha-limits.md`, `run-in-ci.md`.
   - Then `curl -fsSL https://geometer.dev/install.sh | sh` in a new folder (`--prefix`), and a row in the release history below.
7. **Images** (`geo-guard` for servers, `geo` for CI), after the GitHub release is public and before the websites and the docs name them:
   - `gh workflow run images.yml -R GeometerLabs/geometer-core -f version=<V>`. GitHub builds both from `docker/` and the files of the release, and
     signs where they come from. It cannot publish. `gh run download <run> -R GeometerLabs/geometer-core -n images-<V> -D ../release-out/<V>/images`.
   - `tools/release/check-images.sh ../release-out/<V>/images ../release-out/<V> ghcr.io/geometerlabs/geo-guard:<previous V>`. Do not push when a
     line says FAILED.
   - `gh auth token | crane auth login ghcr.io -u <GitHub user> --password-stdin`, then for each image
     `crane push ../release-out/<V>/images/<image> ghcr.io/geometerlabs/<image>:<V>`, and `crane tag ghcr.io/geometerlabs/geo:<V> latest`.
     The digest that `crane push` prints must be the one in `digests.txt`. Do not add `--index`: it pushes a wrapper with another digest,
     which nobody signed and Docker cannot start. Then `crane auth logout ghcr.io`.
   - `gh attestation verify oci://ghcr.io/geometerlabs/geo-guard:<V> --repo GeometerLabs/geometer-core`, the same for `geo`.
   - In `geometer-packs`: the digests and the tag in `bundle/release.json` and `DEFAULT_GUARD_IMAGE` in `bundle/lib/server.ts`. New servers get this Guard.
   - `geo-model-gateway` has its source in `geometer-enterprise/control-plane/model-gateway`. It did not change since 0.1.0, so its image did not either.

**Do not push a tag `v*` to this repository for a release:** it starts the workflow that publishes to npm. The release tag is in
`GeometerLabs/geometer`.

## At a glance

**The order is fixed, and the tools now refuse the wrong one.** Bump the version and commit it (section 3) **before** anything
is requalified (section 4): the release-file cases (R13) keep the whole `Cargo.toml` and `Cargo.lock`, so a bump after the gate
makes them stale again, which cost the 14 to 15 November release about two hours. `qual.py submit --release`,
`qual.py release-build` and `tools/gcp/local_shard.sh --release` refuse a tree whose version is still that of the last release
tag (`tools/release/version_guard.py`); `tools/release/precheck.sh` runs the same check first.

| Section | Step | Done when | Expected (clean release, 4 VMs) |
| --- | --- | --- | --- |
| [3](#3-choose-the-version-and-freeze-main) | Bump to `0.1.0-alpha.N` and freeze `main`; pick the agents commit | `check_version.py` agrees; no old version left in current pages | 10 min |
| [4](#4-requalify) | Pre-check (4.1), then requalify: the gate on 4 runner VMs and the local shard on the Mac, side by side | `geo-qual check` passes, or each exception is in Deferred.md | pre-check 15 min; gate and shard together 45 min; collect, prune, commit 5 min |
| [5](#5-build-the-release-files) | Build: Linux binaries on 2 runner VMs and the macOS binary on the Mac at once ; the images are built and smoke-tested on the VMs right after (20 min in all) | `SHA256SUMS` checks; `release.json` names `HEAD`; `release-collect` shows every image check passing | 20 min |
| [6](#6-check-before-anything-is-public) | Check: `early-checks.sh` during the gate; after the binaries the installer, `geo-guard` on the PATH, the proof by its rule (skip, core set or full), site entry | every check in the section passes | 15 min (core set) to 25; the proof skipped: 10 |
| [7](#7-release-notes-and-the-draft) | Release notes and a draft pre-release | the draft's files download back and match | 10 min |
| [8](#8-the-owners-go) | The owner's go | an explicit yes | |
| [9](#9-publish) | Publish in order: Guard image, its pin in agents (9.3a), release, CI image, open repository, agents tag, website; then record and tag | the live checks in 9.7 pass | |
| [10](#10-after-publishing) | Clean up | nothing left running or billing | |
| [11](#11-if-a-release-is-bad) | Only if a release is bad | the previous release is what people get | |

**Expected time to the owner's go: about 2 hours for a clean release with a full gate and the proof's core set** (10 + 15 + 45 + 5 + 20 + 15 + 10 minutes,
section 8's review not counted), or about **1 hour 40 minutes** when the gate is a `--stale` rerun (25 instead of 45) and the Docker proof is skipped by its
rule (10 instead of 15 for the checks after the binaries); against about 6 hours on 14 to 15 November. The owner's target was 1 hour 30 minutes to 1 hour
45 minutes: a full gate misses it by about 15 minutes, a stale-only gate with the proof skipped meets it. **The first release after these changes runs
the full gate and the full proof (no provenance is recorded yet), so it takes about 2 hours 30 minutes.** These are estimates from recorded case
times and the planner, not a measured release; Deferred D98 items 1 and 3 say what to measure.
A gate that reruns only what a change made stale (`--stale`) takes 20 to 30 minutes instead of 45. Where the 6 hours went and what
changed is in [ADR-0066's addendum](adr/0066-tight-release-gate-for-builders.md#addendum-15-november-2026-a-faster-release).
One-off before the first release run this way: the runner image has to be rebuilt (`qual.py image --yes`, about 20 minutes and $0.25,
the Dockerfile gained the notice tools); start it before the pre-check, since it runs in the cloud. Also once, by the owner: `GEO_GCP_PROJECT=geometerlabs-qual tools/gcp/bootstrap.sh`
(idempotent) to create the image staging repository, `geometer-release-staging`, and let the runner's service account write to it.

**Release window.** From the moment section 3 starts until section 9 ends, no other session runs heavy jobs on the release Mac
(no cargo, npm, Docker builds, `geo-qual`): the owner's release is the only user of the machine lock. Release jobs then run with
`HEAVY_FAST=1 HEAVY_JOBS=6 HEAVY_COOLDOWN=20` in front of the lock wrapper's command: the performance cores too (still niced),
six compile jobs instead of two, and a 20-second cool-down instead of 90 (owner, 15 November 2026: more cores are fine as long as
the system does not heat up). Watch the machine: if it throttles or the fans stay loud for more than a few minutes, go back to the
defaults (`HEAVY_JOBS=2`, no `HEAVY_FAST`, 90 seconds) for the rest of the release. Outside a release window the old limits stand
(section 2, "Heat").

## 1. What a release is

What builders use, and why each piece is in the release:

| Piece | Why builders need it | Made by | Published to |
| --- | --- | --- | --- |
| Guard image | every shop's server runs it; deploy bundles pin it by index digest | `tools/release/build-linux.sh`, `build-guard-image.sh` | `ghcr.io/geometerlabs/geo-guard` (section 9.3) |
| `geo` terminal tarballs (macOS arm64, Linux x86_64 and aarch64) with `geo-guard`, `geo-verify` and `geo-model-gateway`, `SHA256SUMS`, `release.json` | `geometer agent crash-test` and the plugin's crash test run the builder's own agent behind real Guards and need `geo-guard` on the machine; `geo check` and `geo ci` are the engine crash test (plan B8); `geo-model-gateway` stands in front of a model a builder hosts (B73, decision 36) | `tools/release/release.sh` | the GitHub release `v<V>` of `GeometerLabs/geometer` |
| Model gateway image | a builder who hosts their own model runs the gateway in front of it on their server; the deploy bundle's model Guard is pointed at it (`model.selfHosted`) | `tools/release/build-linux.sh`, `build-guard-image.sh --program geo-model-gateway` | `ghcr.io/geometerlabs/geo-model-gateway`, only with the owner's yes for the new package (section 9.3) |
| One-line installer | puts `geo`, `geo-guard`, `geo-verify` and `geo-model-gateway` on the PATH | `release.sh` writes `site/install.sh` from `tools/release/get.sh` | https://geometer.dev/install.sh |
| CI image | `geo ci` in the builder's own GitHub Actions (the agents examples' workflows) | `tools/release/build-image.sh` | `ghcr.io/geometerlabs/geo:<V>` and `:alpha` |
| `geometer-verify` (verifier, contract crate, schemas, bindings, vectors) | anyone checks a shop's exported record with `geo-verify` (the panel and `bundle/export/check.ts` point at it) | `tools/release/export_open.py` | `GeometerLabs/geometer-verify`, tag and release `v<V>` |
| The agents repository at a tag | the panel, the `geometer` command, the templates and the Claude Code plugin | its own tests, at the commit the release was checked with | `GeometerLabs/agents`, tag `v<V>` |
| User docs | how to do all of the above | `tools/docs/build_docs.mjs` from `docs/user/` | https://geometer.dev/docs |
| Download page entry | the files, sizes and digests | public-web `scripts/add-release.mjs` from `release.json` | https://geometer.dev/downloads |
| Release notes | what changed | written by hand | `geometer-releases/agents/releases/<V>.md`, which is also the GitHub release text |

Not part of a builder release: `npx @geometer/init` (`packages/init`). It stays on npm and in this repository as a
package for teams and companies (plan B58), and nothing about it is deprecated. It is published **when it changes**, not
with every builder release (decision 34, ADR-0069); it was last published with `0.1.0-alpha.2`. Section 9.6 says how.

The checkouts sit side by side in the workspace:

| Folder | Repository | Visibility |
| --- | --- | --- |
| `monorepo/` | `GeometerLabs/monorepo` | private |
| `agents/` | `GeometerLabs/agents` (templates, deploy bundle, panel, plugin) | **public** |
| `geometer-releases/` | `GeometerLabs/geometer` (binaries, notes, issues) | **public** |
| `geometer-verify/` | `GeometerLabs/geometer-verify` (Apache-2.0) | **public** |
| `public-web/` | `GeometerLabs/public-web` | private (the site it builds is public) |
| `docs/` | `GeometerLabs/company` | private |

**Version numbers.** One number names `geo`, `geo-guard`, `geo-verify`, every file, the CI image tag and the agents
tag. Alphas are `0.1.0-alpha.N`, published as GitHub pre-releases on the `alpha` channel. A number is never reused: a
fixed release is the next `N`, even when only one file changed. **The Guard image's tag follows the release number**
(`geo-guard:<V>`, section 9.3; decision 34, ADR-0069). The earlier `pathways-preview.N` tags stay in the registry for
templates that still pin them, and are not built again; a release names the Guard index digest it was checked with.

**Why the order matters.** The download page and `install.sh` point at the GitHub release's files, which answer 404 to
everyone else while the release is a draft, so the website goes after the release is published. Pushing an image tag
or a commit to a public repository makes it public at once, so images, the open repository and the agents tag are
built and checked locally before the go and pushed only after it.

## 2. Before you start

**Machine.** A Mac with Apple silicon: `release.sh` refuses anything else. It needs:
- rustup with the musl targets (`rust-toolchain.toml` installs them), zig and Docker with buildx;
- Python 3, Node 22 for public-web, and Node 26 or later for the open repository's binding tests and the agents
  repository;
- `gh`, plus `gcloud` for the GCP runner.

**Heat.** The release Mac overheats under parallel builds. Outside a release window, run one heavy command at a time (cargo, npm
builds and tests, `geo-qual`, Docker builds), niced, with `CARGO_BUILD_JOBS=2` and `CARGO_INCREMENTAL=0`, and leave half a minute to a
minute between them. Claude sessions do this with a lock wrapper (`heavy.sh` in the session's scratchpad; its knobs are
`HEAVY_FAST`, `HEAVY_JOBS` and `HEAVY_COOLDOWN`); `export_open.py --cargo-prefix` and `tools/release/precheck.sh` (`GEO_HEAVY`) take
such a wrapper. **During a release window** (the "Release window" paragraph under "At a glance") the release's own jobs use
`HEAVY_FAST=1 HEAVY_JOBS=6 HEAVY_COOLDOWN=20` instead. Do not start `caffeinate`. Say how long a long run will take, and leave
keeping the Mac awake to the owner.

**Logins**, done by the owner (never paste a secret into a chat):
- GitHub: `gh auth login`, then `gh auth refresh -h github.com -s write:packages` for GHCR.
- Container registry: `gh auth token | docker login ghcr.io -u naval777 --password-stdin`, and `docker logout ghcr.io`
  afterwards.
- The website's host: Netlify today (`npx netlify-cli login`; public-web is linked to the site in
  `.netlify/state.json`, which git ignores; to link again:
  `npx netlify-cli link --id cf5c5eb1-2fe7-4b1a-8672-37e0189f89e5`). After the move to Firebase Hosting (public-web
  README, "Firebase", and its Deferred P21) the Firebase CLI's login replaces it. Every deploy needs the owner's yes.
- GCP: `gcloud auth login` as the geometerlabs account. Cloud jobs run only in a geometerlabs project (owner, 12 Nov 2026): the runner's
  is `geometerlabs-qual` (same billing account as `geometerlabs-prod`, set up 12 Nov), named on every run with `GEO_GCP_PROJECT`; the tools have no default and refuse the old `brahma-447205`. Run `tools/gcp/bootstrap.sh`
  once in that project first. A run costs a few dollars and is approved for requalification; tell the owner before starting
  the release gate.

**Who commits in the public repositories.** Never a personal email address.
- Binaries repository: `Naval Tharun <8762277+naval777@users.noreply.github.com>`, already in its git config.
- `geometer-verify`: `Geometer <noreply@geometer.dev>`, set in its git config on 24 October 2026. In a fresh clone,
  set it before the first commit: `git config user.name Geometer && git config user.email noreply@geometer.dev`.
- `agents`: check `git config user.email` before tagging; the tag is annotated, so it carries that identity.

The private repositories use the owner's usual identity. Commits made by Claude end with the attribution line the
session asks for.

## 3. Choose the version and freeze `main`

1. In the monorepo, set the version in the workspace `Cargo.toml` (`[workspace.package] version`) and in
   `packages/init/package.json` (kept in step with the workspace number, which is the version it carries when it is
   published; it is not published with every release).
2. Refresh the lock file with `cargo update -w`. The check is `python3 tools/release/check_version.py`, which must
   print `one version everywhere: <V>`.
3. Find the previous version written into pages, from the workspace folder:

   ```sh
   grep -rnF --exclude-dir={node_modules,target,dist,.git} '<previous V>' \
     monorepo/docs/user public-web/src/pages geometer-releases/.github agents/README.md agents/examples \
     geometer-docs/src/content/docs
   ```

   Change what describes the current release:
   - `docs/user/install.md`, `run-in-ci.md`, `alpha-limits.md` and `introduction.md`;
   - public-web `src/pages/Docs.tsx`;
   - the public docs (they live in the `geometer-docs` repository, `src/content/docs`, and are what docs.geometer.dev shows): `install.md`,
     `run-in-ci.md`, `alpha-limits.md`, `introduction.md` and `deploy-on-your-server.md` name the version or the CI image tag. Bump them in
     `geometer-docs` and commit there; they are deployed with that repository's own Pages build, not with the website;
   - the agents README's "You need Geometer `<V>` or later" line and **the examples' CI workflows**
     (`examples/*/*/.github/workflows/geometer.yml`, which pin `ghcr.io/geometerlabs/geo:<previous V>`; alpha.3 found them still on alpha.1), in the agents
     repository. These commits go in **before** the agents commit is picked (step 5), so the tagged commit holds them;
   - the support matrix is **not** changed here: its "Downloads" line names the published releases and is updated in 9.8, after publishing;
   - the placeholders in the binaries repository's `bug.yml` and `missed.yml` issue templates.

   Leave records of the past alone: Explanation, the ADRs, Deferred and older release notes; older entries in
   `availability.json`; the `geometer-verify/agents/README.md` line naming its first release.
4. Bring `docs/user/` up to date with what changed for users. At least `alpha-limits.md` and `troubleshooting.md`
   should match the release.
5. **Pick the agents commit.** In `agents/`, on `main`, with a clean tree, note `git rev-parse --short=12 HEAD`. That is
   the commit the release is checked with (section 6) and tagged at (section 9.5). Its own tests are its README's
   (the bundle, the panel, the plugin, the templates and their hand checks); run them through the heat wrapper and
   write down the counts. The tag in 9.5 goes on the commit that adds the Guard pin (9.3a), one commit after this one.
6. Merge everything into `main` (with `-X no-renames` where evidence is involved), **the version bump included**: the bump
   is committed before the pre-check and the gate (section 4), never after (see "At a glance"). From here `main` is **frozen**: no
   commits, not even docs, until the release files are built. In alpha.1 a docs commit landed while the release was
   building, so the macOS files report `1362d228` and the Linux files `05d3f81d`.

## 4. Requalify

The release gate is the required cases of every gate claimed at `locally_verified` or beyond: 140 cases since the 15 November
addendum to [ADR-0066](adr/0066-tight-release-gate-for-builders.md), 129 on the GCP runner and 11 on the Mac. `geo-qual check` fails
on nothing else. Every other case stays runnable on demand (step 8).

**How long.** The runner's half is about 125 minutes of recorded case time, so on **four spot VMs** (the owner asked Google to
raise the project's CPU quota to 40 on 15 November 2026; four VMs use 32 of them) it is about 35 minutes of task time plus boot,
about 45 minutes in all, and about $0.50 of VM time. The local shard is about 15 to 20 minutes of cases plus the Mac's candidate build
(about 15 minutes at the release window's speed, and the previous candidate once per machine). The two run side by side, so a full
requalification is about 45 minutes. Requalifying only what is stale takes 20 to 30: a change in one crate re-runs the cases that
compile it. The 14 to 15 November gate took 2.5 hours because the runner then ran one VM at a time; check the project's quotas
before counting on four: `gcloud compute project-info describe` (global `CPUS_ALL_REGIONS`, 40 asked for) and
`gcloud compute regions describe us-central1` (regional `CPUS`, `N2_CPUS` and `IN_USE_ADDRESSES`, each VM needs 8 CPUs and one address; the regional
limits were measured only in the old project).

1. **Pre-check (about 15 minutes), after the bump is committed.** If `tools/gcp/runner/Dockerfile` changed since the last run
   (the first time after 15 November 2026), start the image build first (it is now one image for x86 and Arm, which a release's aarch64 build needs), since it runs in the cloud while the pre-check runs here:
   `python3 tools/gcp/qual.py image --yes` (Cloud Build, a multi-architecture image, about 30 minutes and $0.40; `submit` and `release-build` refuse without it).
   Then:

   ```sh
   GEO_HEAVY=<heavy.sh> HEAVY_FAST=1 HEAVY_JOBS=6 HEAVY_COOLDOWN=20 tools/release/precheck.sh
   ```

   It checks that the version is the release's, that the release scripts parse and `tools/gcp`'s tests pass, runs geo-guard's whole suite
   with the licence test key, geo-gateway's TLS tests and R13's store and ops units, and prints what is stale and where it would run.
   It builds no candidate and runs no Docker case. Fix what fails and run it again; do not submit the gate on a red pre-check.
2. See what is stale, and keep the report (the pre-check already wrote one at `$TMPDIR/geo-precheck/check.json`):

   ```sh
   cargo run -q -p geo-qual -- check --json > /tmp/geo-check.json   # exit 1 while anything is stale or missing
   cargo run -q -p geo-qual -- check | grep -E 'problem|UNSUPPORTED'
   ```

   A case's freshness comes from its `inputs` and `crates`: the sources of what it compiles and the lock entries of those
   crates' dependencies. A release number alone does not make an engine case stale; the release-file cases (R13) keep the
   whole `Cargo.toml` and `Cargo.lock`, which is why the bump comes first.
3. `python3 tools/gcp/qual.py plan --commit <sha> --stale /tmp/geo-check.json` shows which of the release gate's stale
   cases go to GCP, which stay local, and the estimate. With no selector it plans the whole release gate; `--cases`,
   `--gates` and `--all` plan other cases. It calls nothing on GCP.
4. **Submit the gate and start the shard together.** Tell the owner first (the release gate costs a few dollars of VM time).
   `python3 tools/gcp/qual.py submit --release --commit <sha> --stale /tmp/geo-check.json --yes` uploads only `git archive <sha>`
   (`--release` refuses a version that is still the last release's). Then, while the VMs run:
   - `qual.py status --run <run>`;
   - when it finishes, `qual.py collect --run <run>` downloads, verifies and installs the evidence;
   - `qual.py cleanup --run <run>`. Then confirm nothing is still billing:
     `gcloud compute instances list --project "$GEO_GCP_PROJECT"` should list nothing.
5. Run the local cases with `tools/gcp/local_shard.sh --release --stale /tmp/geo-check.json` (through the lock, with
   `HEAVY_FAST=1 HEAVY_JOBS=6 HEAVY_COOLDOWN=20` in the release window), one at a time: the macOS installed candidates, the static Linux
   verifiers and the donor checks. Start it right after submitting the gate, not after it. Ask the owner before starting it (about
   half an hour of a warm Mac), and say how long. The R13 scripts share `.geometer/r13-work` (ignored by git, a few GB): the candidate
   from this tree is built once for all of them, and the previous candidate once per machine, and **neither is needed on the runner**:
   no case placed on GCP builds or installs a candidate from `PREVIOUS_CANDIDATE_REF` (checked with a search of `tools/` on 15
   November 2026; only the macOS installed cases use it), so there is no warm cache of the previous candidate to keep there. Remove the
   folder to free the space; the next run builds them again. `R13-support-matrix` reads other cases' evidence, so the shard runs it last; if
   the runner's evidence was not collected by then, run it again after collecting (`geo-qual run --case R13-support-matrix`).
6. Run `cargo run -q -p geo-qual -- prune` and commit `qualification/evidence`.
7. Done when `geo-qual check` shows no stale required case, or each case not re-run is listed in Deferred.md with a
   reason and a trigger (alpha.1: D52, nine cases). The evidence commit only adds evidence, so the release is built from
   it (section 5) and the tag holds the code and its evidence together.
8. **A failing case.** Fix it, commit, and rerun **only that case** with `qual.py submit --release --cases <id,id> --commit <sha> --yes`
   or `geo-qual run --case <id>`; then run the pre-check's cheap part (`tools/release/precheck.sh`) again if the fix touched a crate it
   covers. A fix in a crate makes every case that compiles it stale: `geo-qual check` says which, and `--stale` runs exactly those.

**On demand.** Everything outside the gate still runs when named, for instance when its subject changes:
`geo-qual run --case <id>` here, or `qual.py submit --cases <id,id>` on the runner. The owner's private-app cases
(`R3-authorized-app`, `R4-authorized-gateway-parity`, `R5-authorized-app-workloads`), the measurements
(`R13-guard-latency`, `R13-evidence-costs`, `R16-pq-costs`), the two exact copies moved off on 15 November 2026
(`R15-review-host-and-cli`, `R8-rule-pipeline`) and the never-required ones are in ADR-0066's tables and addendum.

## 5. Build the release files

The Linux binaries are built on **two runner VMs, one per architecture, at the same time**, while the Mac builds the macOS file:
x86_64 on an `n2-standard-8` and aarch64 **natively on an Arm VM** (`t2a-standard-8`, owner's yes of 15 November 2026), so nothing runs
under emulation. Estimated 10 to 15 minutes for both together (the Mac took about 40 minutes per architecture one after the other); the first run
measures it. The Mac build of everything stays as the fallback (the second block), and `--arm-mode qemu` is the fallback inside the runner: it
builds aarch64 on the x86 VM under qemu, which is slower. The tree must carry the release's version: `release-build` refuses the previous
release's. Both VMs need CPU quota: 16 CPUs in all, and **the project's global `CPUS_ALL_REGIONS` was 12 on 15 November**, so one VM at a time
until Google grants the 40 the owner asked for (Arm VMs also need `T2A_CPUS`, which is 96 in us-central1). Check before building.

```sh
cd monorepo
git status --short                         # must print nothing
git rev-parse --short=12 HEAD              # the revision release.json will name and the tag will mark
# 1. the Linux files on the runner (spot VMs, about $0.20; --arm-mode qemu is the fallback); does not wait
python3 tools/gcp/qual.py release-build --commit HEAD --yes
# 2. meanwhile, the macOS file on the Mac (the release window's HEAVY_* settings, section 2)
tools/release/release.sh --out <OUT> --skip-linux
# 3. when `qual.py status --run <run>` says SUCCEEDED
python3 tools/gcp/qual.py release-collect --run <run> --out <OUT>      # downloads, checks every digest, prints them
python3 tools/gcp/qual.py cleanup --run <run>                          # and `gcloud compute instances list` lists nothing
tools/release/release.sh --out <OUT> --linux-prebuilt --skip-macos     # SHA256SUMS and release.json over all three
(cd <OUT>/release && shasum -a 256 -c SHA256SUMS)
# the CI, Guard and model gateway images are already built, pushed to staging and smoke-tested (below); only the Mac fallback builds them here:
#   tools/release/build-image.sh --version <V> --dist <OUT>/release --platform arm64   (and amd64), then section 9.3 steps 0 to 3
```

**The images are built on the same VMs, right after the binaries** (15 November 2026; about 5 to 8 more minutes there, against about 20 on
the Mac). Each VM builds **its own platform's** three images from the binaries it just made, with no second compile, using the Mac's
scripts (`build-guard-image.sh --binary <the keyed geo-guard> --share <notices> --terms TERMS.md`, the same with `--program geo-model-gateway
--dist`, and `build-image.sh`): the Guard image holds the `geo-guard` built with `deploy/release/licence-keys.production.txt`, the downloads hold
the keyless one. Each image is pushed as an OCI image to the **staging registry**
`us-central1-docker.pkg.dev/geometerlabs-qual/geometer-release-staging` (images `geo-guard`, `geo-model-gateway` and `geo`, tags
`<V>-amd64` and `<V>-arm64`; 30-day cleanup), pulled back **by its digest**, and smoke-tested on its own platform, natively:
`guard-image-smoke.sh` (with `GEO_SMOKE_EXPECT_PRODUCTION=1`, which also reads `GET /admin/licence` from the running image and requires fleet's kid
from the keys file, `test_key` false and `build` production), `model-gateway-image-smoke.sh`, `geo --version` in the CI image, and
`installer-container-check.sh` (the one-line installer in a clean Alpine container against the tarball, a changed download refused) beside them.
The logs and a record (`images.json`) go in the run's files. The CI image uses a registry layer cache (`<staging>/cache/geo:<platform>`). `release-collect`
downloads the records into `<OUT>/work/images-<arch>.json` and the logs into `<OUT>/work/image-logs-<arch>/`, **refuses when any smoke check
failed**, and prints the platform digests: those are the digests the owner approves in section 8 and section 9 publishes, with no rebuild.
One-off, by the owner: run `tools/gcp/bootstrap.sh` once more in geometerlabs-qual (it is idempotent) to create the staging repository and let
the runner's service account write to it. `qual.py release-build` also uploads `../geometer-releases/TERMS.md` (a public text file; `--terms`
changes the path) because the Guard and gateway images carry the terms: the only file uploaded besides `git archive`.

**Fallback, all on the Mac** (about 40 minutes per architecture, one after the other; use it when the runner is unavailable or a
VM build fails): `tools/release/release.sh --out <OUT>` instead of steps 1 to 3, then the same checks and images.

What the runner does for each architecture is exactly the Mac's section 9.3 steps 0 and 1, in `tools/gcp/task.py` (`release_build`):
notices and SBOMs (`notices.sh`, `sbom-own-licences.py`), then `build-linux.sh --arch <arch> --release-names --share <notices>
--guard-image-keys deploy/release/licence-keys.production.txt`. So the licence rule holds as before: the downloadable `geo-guard` is
built with **no** key (the script refuses `GEO_GUARD_LICENCE_KEYS` in the environment), and the Guard image's `geo-guard` is built a
second time with fleet's production public keys, which sit in the repository (public keys only) and so are in the archive. The
commit stamp in the files is the product commit (a `COMMIT` file written from the run's commit), and `release.sh --linux-prebuilt`
refuses files stamped with another one. On the Arm VM the Linux `geo` of that architecture runs natively and writes the adapter bundle directly (the Mac needs a container for it). Only with
`--arm-mode qemu` does the aarch64 task register qemu with the x86 VM's Docker (`tonistiigi/binfmt`). The Arm VM's image is the same tag as the x86 one
(one multi-architecture image) but carries no notice tools: the x86_64 task publishes the notices and the Arm task takes them, so the Arm task starts
building only after the notices step (about 4 minutes). `release-collect` puts
the tarballs and their `.sha256` in `<OUT>/work`, the keyed `geo-guard` of each architecture in `<OUT>/work/guard-image-<arch>/` and the
notices in `<OUT>/work/.share-<V>`, which section 9.3's steps 2 and after use as written (`DIR` is `<OUT>/work`).

**Not yet run on the runner** (first run of this path: Deferred D98): compare the first set of runner-built files with a Mac build
of the same commit (the digests differ because the paths and toolchain builds differ; compare `geo --version`, the file lists, the
`geo-guard` licence behaviour and the smoke tests), and record the measured minutes in "At a glance". Until one such comparison is done,
build on the Mac if anything about the runner build looks unusual.

- `<OUT>` is any folder outside the repository. `<OUT>/release` gets these files, which are what people download:
  - `geo-<V>-macos-arm64.tar.gz`, `geo-<V>-linux-x86_64.tar.gz` and `geo-<V>-linux-aarch64.tar.gz`, each with `geo`,
    `geo-guard`, `geo-verify` and `geo-model-gateway`;
  - `SHA256SUMS` and `release.json`.

  `<OUT>/site/install.sh` is the installer with the version written in. `<OUT>/work` holds the build, which is large;
  delete it once the release is out.
- Check that the `commit` in `release.json` equals the `HEAD` printed above.
- The CI images are loaded into the local Docker as `ghcr.io/geometerlabs/geo:<V>` (arm64, this Mac's platform) and
  `:<V>-amd64`. `build-image.sh` never pushes.
- The Guard image is built from the same tree with the steps 0 to 3 of section 9.3: notices; the two Linux builds, in
  which the image's geo-guard is built a second time with the production licence keys (`--guard-image-keys`,
  ADR-0070) while the downloads' has none; one image per platform; the smoke test. Build and smoke-test it now; push it
  only in section 9.

## 6. Check before anything is public

ADR-0049 decision 7 lists what must pass. Write down the result of each check for the record (section 9.8). Most of what used to wait for
the binaries runs earlier, or on the release VMs:

**While the gate and the binary build run** (not on the critical path; release-window heat settings; one command):
`GEO_HEAVY=<heavy.sh> tools/release/early-checks.sh --workspace <the workspace folder>` runs the version checks, checks the agents checkout is clean
and prints its commit, exports and builds and tests the open repository (the "Open repository" bullet below, up to its fixture step) and runs
public-web's content checks and build. Nothing in it needs the built files. `--skip site,open,agents` leaves steps out.

**On the release VMs, already done when `release-collect` succeeds** (section 5): the Guard, model gateway and CI images on their own platforms, the
production licence check, and the installer in a clean container. They replace the "Guard image", "Model gateway image" smoke tests and half of
"Terminal installer" below for the Linux platforms; the Mac still checks the installer with the macOS file.

**After the binaries, on the Mac** (about 10 to 25 minutes):

- **Terminal installer (macOS).** Serve `<OUT>/release` with `python3 -m http.server <port>`, then run
  `GEO_BASE_URL=http://127.0.0.1:<port> sh <OUT>/site/install.sh --prefix <tmp> --home <tmp>/records`. Then
  `<tmp>/bin/geo --version` prints `<V>`, and `<tmp>/bin/geo-guard --version`, `<tmp>/bin/geo-verify --version` and
  `<tmp>/bin/geo-model-gateway --version` each print `<name> <V>` (for example `geo-guard <V>`) and exit 0; a usage message or a non-zero exit is a failure
  (before alpha.4, `geo-guard` and `geo-verify` printed usage and exited 2 and 64).
- **The builder's crash test with the installed `geo-guard`.** In `agents/` at the commit from section 3, with
  `GEO_GUARD_BIN=<tmp>/bin/geo-guard`, run the crash test of the example agent from the agents README ("A crash test
  for your agent"): the good example holds every situation, the broken one fails the situation the README names.
- **Clean Mac (no Docker, no Homebrew).** On a Mac that has neither (a new user account or a fresh virtual machine),
  from nothing set up:
  - the installer ends by printing `geo doctor --fix` (piped) or offering it (in a terminal);
  - with Homebrew added, `geo doctor --fix` shows the exact commands, asks, installs Colima and continues;
  - `geo practice --check` then gives a first result without reading any documentation.
  Write down where a newcomer got stuck. Until this has been done on a real clean Mac, the install guide keeps its
  "Tested only in part" note for the Docker offers.
- **Linux.** `R13-linux-containers` (local) and `R13-linux-runner-refund` (GCP) cover the tarballs in the
  requalification; the release VMs' installer check covers the files themselves.
- **CI image.** Run the image's `geo ci` on the refund sample (the command in `docs/user/run-in-ci.md`), for both
  platforms, using the staged images (`docker pull <staging>/geo@<digest>`). It must give the same outcome, problems and exit code as the
  installed binary. `R13-linux-image-ci` is the qualification case for this.
- **The Docker proof of the bundle against the Guard image: skip, core set or full, by a rule** (15 November 2026; it took about 65 minutes three
  times on the 14 to 15 November release). **Which image:** the proof signs its leases with RFC 8032's published test key, so it needs a Guard image
  built with that key. The staged and published image carries the production key and **cannot run it** (do not pull or tag it for this step). Use the
  test-key image: build it from a test-key `geo-guard` (`cargo build --release -p geo-guard`, no `GEO_GUARD_LICENCE_KEYS`) with
  `tools/release/build-guard-image.sh --version test --binary <that geo-guard> --tag geo-guard:local-b14`, the way
  `adapters/boundaries/guard/tests/container.rs` builds its image (the proof's default `GUARD_IMAGE`). The production image's own behaviour is checked
  by the smoke test on the VMs. If the rule below says skip, nothing is built. Run, in `agents/`:

  ```sh
  GUARD_INPUT_DIGEST=$(cargo run -q -p geo-qual -- list --digests | awk '$1=="R16-guard-unchanged"{print $2}') \
    node bundle/test/proof/same-as-last.ts <the last full proof's results.json>      # exit 0 skip, 10 core set, 20 full
  ```

  - **0, skip**: `bundle/` and `modules/` (git trees) and the Guard's code (the digest of `R16-guard-unchanged`) are those of the last clean,
    full, passing proof. Write the last proof's date and agents commit in the record. The Guard image itself was smoke-tested by digest on the VMs.
  - **10, core set** (about 10 minutes, not yet timed): the Guard digest is unknown. Run `GUARD_IMAGE=geo-guard:local-b14 GUARD_INPUT_DIGEST=… node
    bundle/test/proof/run.ts --shops 1 --only licence-block,isolation,held,licence,tripwire,webhook` (the one-shop deploy, the licence block and
    wind-down, isolation, a held refund surviving, the tripwires and the webhook).
  - **20, full proof**: `bundle/` or `modules/` or the Guard changed, or there is no earlier clean full proof. Run `bundle/test/proof/run.ts` with
    the default sizes 1, 5 and 10, with the same test-key image (the 25-shop step is measured on the Operator server, agents `bundle/Deferred.md`). Keep its `results.json` for next time.

  The first release after this rule has no recorded provenance, so it runs the full proof.
- **Open repository, the one step left:** verify one of its fixture packs with the built `geo-verify` (the rest ran in `early-checks.sh`).
- **Site.** After the binaries: the website steps of section 9.7 up to the build (the release entry needs `release.json`), look at the result with
  `npm run preview`. Do not deploy. Then put the files back, because `add-release.mjs` refuses a version that is
  already listed, and section 9.7 runs it again with the real publish date:
  `git checkout -- public/install.sh src/data/availability.json`. Skip `build_docs.mjs`: the public docs moved to docs.geometer.dev (the `geometer-docs`
  repository), so the website holds no docs build.

**The open repository's commands**, which `early-checks.sh` runs: export and commit locally with the commands below, clone the local repository into a
temporary folder, and in the clone's `agents/` folder `cargo build --locked --release -p geo-verify`, `cargo test --locked`, and `export_open.py --target <clone> --check-only`.

### The open repository (local until the go)

`geometer-verify` and `geometer-releases` hold one folder per Geometer product (owner's decision 67): `agents/` is Geometer Agents, `trust/` is Geometer Trust,
and a later product adds its own folder. `export_open.py` writes only `geometer-verify/agents/` (and the Cargo workspace root is `agents/Cargo.toml`, so
every cargo command on the exported tree runs in `agents/`). `trust/`, `.github/workflows/trust-*.yml` and `.github/workflows/gateway-release.yml` belong to
the Trust exporter: the Agents export never writes, deletes or rewrites them and its leak check skips them. Release notes of Geometer Agents are
`geometer-releases/agents/releases/<V>.md`; Trust's are listed under `geometer-releases/trust/`. GitHub release assets and their download URLs do not depend on these folders.

```sh
python3 tools/release/export_open.py --target ../geometer-verify --ref <sha>
cd ../geometer-verify && git status --short && git add -A
git commit -m "Geometer <V>: export"   # as Geometer <noreply@geometer.dev> (section 2)
```

- The export's `cargo` runs (contractgen) build into a temporary `CARGO_TARGET_DIR`, outside the export, so no `target/` folder lands in
  `geometer-verify` for the leak check to find (alpha.3 needed it deleted by hand). `export_open.py` uses your own `CARGO_TARGET_DIR` when you set one.
- Re-export every release, even when the verifier did not change: the crates' versions follow the release number.
- The leak check fails on any file outside the allow-list, and on any reference to closed code, private
  infrastructure or a local path. Fix the cause in the monorepo, never in the export.
- The repository's own files (the root README, LICENSE, NOTICE, SECURITY.md and `.github/workflows/agents-ci.yml`, and `agents/README.md`, `agents/CONTRIBUTING.md`
  and `agents/docs`) are written by hand and are never overwritten. `agents/README.md` names its first release, and nothing else in it carries the version.

## 7. Release notes and the draft

1. Write `geometer-releases/agents/releases/<V>.md`, starting from the previous one. It has:
   - the release date in bold on the first line;
   - what changed for builders;
   - the downloads table, the CI image tag, the Guard image's index digest and the agents tag. The index digest exists only after the Guard push (9.3 step 4), so write the draft with a
     placeholder and put the digest in before 9.1 (`gh release edit v<V> --repo GeometerLabs/geometer --notes-file agents/releases/<V>.md`);
   - a link to the install page (https://docs.geometer.dev/install), which is the one copy of the install steps;
     the notes and the repository README do not repeat them;
   - "Check your download";
   - the known limits, which include this line (owner, 11 November 2026, [ADR-0066](adr/0066-tight-release-gate-for-builders.md) item 3):
     "Six qualification cases run on demand, not in the release gate. R4 (the gateway) no longer has an independent-application
     case in the gate; it runs on owned fixtures only. R3 and R5 keep an independent application."
     (Two more cases were moved off on 15 November 2026, `R15-review-host-and-cli` and `R8-rule-pipeline`; they are exact copies of cases that stay,
     so the sentence is not changed.)

   Commit it, and push only after the go.
2. Create the draft, which only the organisation's members can see:

   ```sh
   cd geometer-releases
   gh release create v<V> --repo GeometerLabs/geometer --target main --draft --prerelease \
     --title "Geometer <V>" --notes-file agents/releases/<V>.md \
     <OUT>/release/geo-<V>-macos-arm64.tar.gz \
     <OUT>/release/geo-<V>-linux-x86_64.tar.gz <OUT>/release/geo-<V>-linux-aarch64.tar.gz \
     <OUT>/release/SHA256SUMS <OUT>/release/release.json
   gh release download v<V> --repo GeometerLabs/geometer --dir <tmp> && (cd <tmp> && shasum -a 256 -c SHA256SUMS)
   ```

## 8. The owner's go

Show the owner:
- the draft's URL;
- the results of section 6;
- the Guard image's platform digests and the agents commit;
- what is deferred and why;
- the notes.

Nothing in section 9 happens without an explicit go. The go covers pushing the repositories and the images as well.

## 9. Publish

**The order is not the numbers' order** (alpha.3 found the release published before the Guard image, so its notes and the agents pin lacked the
Guard digest). Go in this order: **9.3** steps 4 and 5 (push and index the Guard image, then pull it back) → **9.3a** (pin it in the agents repository) →
put the index digest into the notes → **9.1** (publish the release) → 9.2 (CI image, any time before 9.7) → 9.4 → **9.5** (agents tag) → 9.6 → 9.7 → 9.8.

### 9.1 The GitHub release

Only after 9.3a: the notes carry the Guard index digest and the agents tag.

```sh
cd geometer-releases && git push
gh release edit v<V> --repo GeometerLabs/geometer --draft=false --prerelease
curl -sIL -o /dev/null -w '%{http_code}\n' https://github.com/GeometerLabs/geometer/releases/download/v<V>/SHA256SUMS   # 200
```

### 9.2 The CI image

**When the images came from the release VMs (section 5)** the images are copied to ghcr.io by digest, with no rebuild, so that the digests the
owner approved in section 8 are the ones published. `crane` is open source (`brew install crane`):

```sh
S=us-central1-docker.pkg.dev/geometerlabs-qual/geometer-release-staging
I=ghcr.io/geometerlabs/geo; V=<V>
gcloud auth print-access-token | crane auth login us-central1-docker.pkg.dev -u oauth2accesstoken --password-stdin
# release-collect prints each staged image's INDEX digest (the index also holds an attestation manifest). Copy the
# linux/<arch> MANIFEST out of it, never the index itself: ghcr_index.py and the index step below refuse an index (0.1.0).
platform() { crane manifest "$S/$1@$2" | jq -r --arg a "$3" '.manifests[] | select(.platform.os=="linux" and .platform.architecture==$a) | .digest'; }
AMD=$(platform geo sha256:<geo index digest from release-collect> amd64); ARM=$(platform geo sha256:<same index> arm64)
gh auth token | crane auth login ghcr.io -u naval777 --password-stdin          # write:packages; `docker logout ghcr.io` and `crane auth logout` afterwards
crane copy "$S/geo@$AMD" "${I}:${V}-amd64" && crane copy "$S/geo@$ARM" "${I}:${V}-arm64"
[ "$(crane digest "${I}:${V}-amd64")" = "$AMD" ] && [ "$(crane digest "${I}:${V}-arm64")" = "$ARM" ] && echo digests kept
# the staged manifests are OCI, so the index keeps its annotations; it is made over the two digests, nothing is rebuilt
docker buildx imagetools create -t "${I}:${V}" -t "${I}:latest" \
  --annotation "index:org.opencontainers.image.source=https://github.com/GeometerLabs/geometer" \
  --annotation "index:org.opencontainers.image.description=Geometer for CI: geo with the Docker command line. Uses the host's Docker through its socket." \
  --annotation "index:org.opencontainers.image.version=${V}" \
  "${I}@$AMD" "${I}@$ARM"
docker buildx imagetools inspect "${I}:${V}"   # one index, linux/arm64 and linux/amd64, the two digests above
```

(`gcloud artifacts docker images copy` cannot reach ghcr.io, hence `crane`, which keeps each manifest, and so its digest, exactly. Not yet run: Deferred D98.)

The Mac fallback (images built locally, section 5):

```sh
I=ghcr.io/geometerlabs/geo; V=<V>
docker tag "${I}:${V}" "${I}:${V}-arm64"
docker push "${I}:${V}-arm64" && docker push "${I}:${V}-amd64"
docker buildx imagetools create -t "${I}:${V}" -t "${I}:latest" \
  --annotation "index:org.opencontainers.image.source=https://github.com/GeometerLabs/geometer" \
  --annotation "index:org.opencontainers.image.description=Geometer for CI: geo with the Docker command line. Uses the host's Docker through its socket." \
  --annotation "index:org.opencontainers.image.version=${V}" \
  "${I}:${V}-arm64" "${I}:${V}-amd64"
docker buildx imagetools inspect "${I}:${V}"   # one index, linux/arm64 and linux/amd64
```

- Always write the braces (`"${I}:alpha"`). In zsh, `$I:alpha` applies the `:a` modifier to `$I` and pushes the
  wrong tag.
- The package is public and linked to `GeometerLabs/geometer`. This was done by hand once (GeometerLabs → Packages →
  geo → Package settings), because the first push was private and the annotation alone did not link it.
- Check that the image pulls without signing in: run `docker logout ghcr.io`, then
  `docker pull --platform linux/amd64 "${I}:${V}"`.
- This image is what builders run in their own GitHub Actions (`geo ci`). That is their CI, not ours: nothing here
  adds a workflow to any Geometer repository.

### 9.3 The Guard image

**Since 0.2.3 the images are made as in step 7 of "The way since 0.2.2" at the top.** The rest of this section is the way before that. Its scripts in `tools/release/` stayed in the archived monorepo.

`ghcr.io/geometerlabs/geo-guard` is what every shop's server runs. Its tag is the release number, `geo-guard:<V>`
(decision 34, ADR-0069). Before that it was published on its own line: the owner said yes for `pathways-preview.1` on
3 November 2026 and for `pathways-preview.2` on 4 November (built after the licence-field fix, so its SBOMs name
Geometer's closed crates `LicenseRef-Geometer-Alpha-Terms`; `.1` is superseded but lives in the same package, see
Visibility below). Those tags and the floating `:pathways-preview` stay in the registry for templates that still pin
them; **nothing moves `:pathways-preview` any more**. Every new tag needs its own yes. Builders' deploy bundles pin the
image by the **index digest** (`ghcr.io/geometerlabs/geo-guard@sha256:...`), never by a floating tag. Until the package
is public, a builder gets the image as a file and loads it
(`docker save`, then `docker load`; the agents bundle README says how). The description is "Geometer Guard for
the deploy bundle." (owner, 25 December 2026: Guard is for production; images published before that day carry an older,
longer sentence). In the commands below `V` is the
release number, which is also the Guard tag (for example `0.1.0`).

**When the Linux files came from the runner (section 5), steps 0 and 1 are already done**: `DIR` is `<OUT>/work`, which holds `.share-<V>`
and `guard-image-<arch>/geo-guard` as `qual.py release-collect` left them. Start at step 2.

```sh
# 0. The notices first, on their own (4 minutes, before any 40-50 minute build): cargo deny, cargo about and
#    the SBOMs. Geometer's own crates must not appear in THIRD_PARTY_NOTICES.txt (`grep -ciE '\bgeo[-_]'` says 0), and the
#    SBOMs must give the closed ones LicenseRef-Geometer-Terms (LicenseRef-Geometer-Alpha-Terms before 0.1.0) and geo-contracts / geo-verify Apache-2.0 (the script
#    exits 1 otherwise). Both builds then take --share.
V=<the release number>
mkdir -p "DIR/.share-$V"
tools/release/notices.sh --src . --out "DIR/.share-$V" --candidate "$V"
python3 -I tools/release/sbom-own-licences.py "DIR/.share-$V"

# 1. The binaries, one architecture per command (x86_64 about 43 minutes and aarch64 about 37 on the throttled Mac,
#    through the heavy-command lock; 50 minutes to an hour each in preview.1, when the notices were written in the same run).
#    The licence keys (ADR-0062, ADR-0070): the downloads' geo-guard is built with NO key (a developer's Guard has no
#    [licence] block, and a build with production keys refuses to start a shop's Guard without one), so do NOT export
#    GEO_GUARD_LICENCE_KEYS (build-linux.sh and build.sh refuse it). The Guard image's geo-guard is built a second time by
#    --guard-image-keys <absolute path of the file of fleet's production public keys> (geo-guard's build script reruns on
#    the variable, so geo-guard should be the only crate rebuilt; the time is not measured yet), into DIR/guard-image-<arch>/geo-guard. The file holds fleet's public keys only (`licence key show`);
#    never the test key (the build refuses it beside another key). After step 3, check `GET /admin/licence` on a started
#    image shows fleet's kid with "test_key": false and "build": "production".
K="$PWD/deploy/release/licence-keys.production.txt"   # fleet's production public keys (kid 81d62df524ecd4fa, made 14 Nov 2026)
tools/release/build-linux.sh --candidate "$V" --arch x86_64 --release-names --share "DIR/.share-$V" --out DIR --guard-image-keys "$K"
tools/release/build-linux.sh --candidate "$V" --arch aarch64 --release-names --share "DIR/.share-$V" --out DIR --guard-image-keys "$K"

# 2. One image per platform, from the keyed geo-guard (--binary), with the notices of step 0. --terms is
#    geometer-releases/TERMS.md (the build fails without it, and without notices).
I=ghcr.io/geometerlabs/geo-guard
for P in amd64 arm64; do
  A=$([ "$P" = amd64 ] && echo x86_64 || echo aarch64)
  tools/release/build-guard-image.sh --version "$V" --binary "DIR/guard-image-$A/geo-guard" --share "DIR/.share-$V" \
    --terms ../geometer-releases/TERMS.md --platform "$P" --tag "${I}:${V}-${P}"
done

# 3. Smoke-test each image before pushing (amd64 runs under emulation). Prints PASS/FAIL per check and exits 1 on any
#    failure: compile on a copy of the Razorpay template writes a bundle; verify-bundle --config says "tripwires: passed
#    10 of 10" (8 of the policy, 2 of the template's [licence] block); run with tool = "whatsapp" exits 1 with the one `cannot start: the policy bundle names tool "razorpay" ...`
#    line and nothing on stdout; run with the [licence] block removed exits 1 with the one `cannot start: this Guard serves a shop, and this
#    release of Guard runs a shop only under Geometer's licence ...` line (step 3b: a placeholder or test-key image fails here, so it can
#    never pass as a release); run with the right tool prints `geo-guard ready` and `docker stop` exits 0; the notices,
#    terms and SBOMs are listed in /usr/share/doc/geo-guard/ and the image has no shell. Do not push on a FAIL. Also look
#    inside (the image has no shell: `docker create`, then `docker cp CID:/usr/share/doc/geo-guard/. DIR2`): `NOTICE` equals
#    tools/release/guard-image-NOTICE and `python3 -I tools/release/sbom-own-licences.py DIR2` exits 0.
for P in amd64 arm64; do tools/release/guard-image-smoke.sh "$P" "${I}:${V}-${P}"; done

# 4. (Images built on the Mac.) Push the two platform tags, then write the index (below). **Images from the release VMs** are copied by digest
#    instead, the same way as in 9.2, for `geo-guard` and `geo-model-gateway`:
#      S=us-central1-docker.pkg.dev/geometerlabs-qual/geometer-release-staging; I=ghcr.io/geometerlabs/geo-guard
#      AMD=$(platform geo-guard sha256:<geo-guard index from release-collect> amd64); ARM=$(platform geo-guard <same> arm64)   # platform(): see 9.2
#      crane copy "$S/geo-guard@$AMD" "${I}:${V}-amd64"; crane copy "$S/geo-guard@$ARM" "${I}:${V}-arm64"
#      python3 -I tools/release/ghcr_index.py --repo geometerlabs/geo-guard --version "$V" --tag "$V" --digest amd64=$AMD --digest arm64=$ARM \
#        --annotation org.opencontainers.image.source=https://github.com/GeometerLabs/geometer --annotation org.opencontainers.image.version="$V" \
#        --annotation "org.opencontainers.image.description=Geometer Guard for the deploy bundle." \
#        --annotation org.opencontainers.image.licenses=LicenseRef-Geometer-Terms | tee guard-index.txt   # 9.3a reads the digests from this file
#    `--digest` keeps each manifest exactly (it refuses one that is not that OCI manifest on ghcr.io) and writes only the index. Steps 0 to 3 are done on the VMs.
#    The Mac's own push, for the fallback: Write the braces in zsh (see 9.2). `docker push` needs a
#    login: `gh auth token | docker login ghcr.io -u <github user> --password-stdin` (write:packages), and
#    `docker logout ghcr.io` afterwards, so no credential stays on the machine; ghcr_index.py asks `gh auth token` itself.
docker push "${I}:${V}-arm64" && docker push "${I}:${V}-amd64"
python3 -I tools/release/ghcr_index.py --repo geometerlabs/geo-guard --version "$V" --tag "$V" \
  --annotation org.opencontainers.image.source=https://github.com/GeometerLabs/geometer \
  --annotation "org.opencontainers.image.description=Geometer Guard for the deploy bundle." \
  --annotation org.opencontainers.image.version="$V" \
  --annotation org.opencontainers.image.licenses=LicenseRef-Geometer-Terms | tee guard-index.txt   # 9.3a reads the digests from this file
docker buildx imagetools inspect "${I}:${V}"   # an OCI index: linux/amd64 and linux/arm64, with the annotations

# 5. Pull each platform back from the registry by the index digest and run the smoke test on that. Docker's classic image
#    store matches a pull to an identical local image, so remove the local tag first (`docker rmi "${I}:${V}-${P}"`) for a
#    real download; the image id must equal the tested one; it keeps one platform per digest reference, so `docker rmi` the
#    digest reference before the other platform.
docker pull --platform linux/amd64 "${I}@sha256:<index digest>" && tools/release/guard-image-smoke.sh amd64 "${I}@sha256:<index digest>"
```

- **Why `ghcr_index.py` and not `imagetools create`.** The Docker image store builds Docker-format images, and
  `docker buildx imagetools create --annotation index:...` then writes a Docker manifest list and silently drops the
  annotations (the public `geo` index has none). GHCR shows a multi-platform package's description from the index
  annotation, so the script rewrites each platform manifest to OCI media types (same config and layer blobs, so the image
  id is the one that was tested), tags it under its `-amd64` / `-arm64` name again and writes the OCI index under
  `$V` (the release number). The digest builders pin is that **index** digest; the platform manifests have their own.
- **In the image**, under `/usr/share/doc/geo-guard/` (root-owned, read-only): `THIRD_PARTY_NOTICES.txt` and the
  `sbom-*.cdx.json` files (the tarball's `share/`: three since the web workspace was removed, four before), `TERMS.md` (the closed binary's terms, from `geometer-releases`; not
  copied into this repository, so there is one source) and `NOTICE` (`tools/release/guard-image-NOTICE`: the binary is
  closed and covered by `TERMS.md`, open-source components keep their licences, the verifier is Apache-2.0). The image
  has no shell: look with `docker create` and `docker cp CID:/usr/share/doc/geo-guard -`.
- **Labels**: title, description, version, `source`, `licenses` (`LicenseRef-Geometer-Terms` since 0.1.0) and
  `dev.geometer.notices`. The config's `source` label is what links the package to `GeometerLabs/geometer` on the first
  push (check: `gh api /orgs/GeometerLabs/packages/container/geo-guard --jq '[.visibility, .repository.full_name]'`).
- **Visibility**: the first push is private, and the REST API has no call to change it. The owner clicks: GeometerLabs,
  Packages, `geo-guard`, Package settings, Change visibility, Public. A public package cannot be made private again.
  **Visibility belongs to the whole package, not to a version**: every version becomes public, including superseded tags
  (`pathways-preview.1`, whose SBOMs call the closed crates Apache-2.0) and the untagged Docker-format manifests each push
  leaves. Versions that must not be public are deleted first (the owner's click too: Packages, `geo-guard`, the version,
  Delete; a script does not delete package versions).
  Then check an anonymous pull (9.2), or without Docker (so nothing is signed out): a token from
  `https://ghcr.io/token?scope=repository:geometerlabs/geo-guard:pull` (401 while the package is private) and a GET of the
  manifest with it.
- **Signing & release hygiene (ADR-0052 Slice 18)**: use `tools/release/sign-release.sh` and `tools/release/verify-guard-release.py` as documented in [Verifying Signatures, SBOMs, and Guard Release Hygiene (ADR-0052 Slice 18)](#verifying-signatures-sboms-and-guard-release-hygiene-adr-0052-slice-18) below. macOS signing stays tracked under U21, and signing is not an outside review or a load test (ADR-0052 §9).

**The model gateway's image** (B73, plan decision 36: offered to builders who host their own models). It is made from
the same Linux tarballs, the same way: the static `geo-model-gateway` from `adapters/programs/`, the same distroless
base pinned by the same digest, and the notices, `TERMS.md` and its own `NOTICE` (`tools/release/model-gateway-image-NOTICE`)
under `/usr/share/doc/geo-model-gateway/`. Its Dockerfile is `apps/model-gateway/Dockerfile`. It has no `HEALTHCHECK`
(no shell, and no self-check subcommand yet): probe `GET /healthz` from outside. `ghcr.io/geometerlabs/geo-model-gateway`
is a new package: its first push, and its visibility, need the owner's yes, as Guard's did. Until then a builder gets the
`geo-model-gateway` program from the terminal download, or the image as a file (`docker save`, then `docker load`).

```sh
# After steps 0 and 1 above (the tarballs carry geo-model-gateway): one image per platform, then the smoke test, which
# runs `--version`, `account create` and `token issue` from the image, `serve` on the stand-in upstream (healthz, 401
# without a token, 200 with one, no prompt in the log), `docker stop` exiting 0, the notices and no shell.
G=ghcr.io/geometerlabs/geo-model-gateway
for P in amd64 arm64; do
  tools/release/build-guard-image.sh --program geo-model-gateway --version "$V" --dist DIR \
    --terms ../geometer-releases/TERMS.md --platform "$P" --tag "${G}:${V}-${P}"
  tools/release/model-gateway-image-smoke.sh "$P" "${G}:${V}-${P}"
done
# Push only with the owner's yes, as step 4 above with --repo geometerlabs/geo-model-gateway and the description
# "Geometer model gateway for builders who host their own models."
```

### 9.3a The agents pin (after the Guard push, before the agents tag)

`install.sh` in the agents repository refuses an empty pin, and the agents tag must point at the commit that holds it. Right after the Guard index is
written (step 4; keep its output: `... ghcr_index.py ... | tee guard-index.txt`), fill `agents/bundle/release.json`:

```sh
python3 tools/release/fill_agents_pin.py --release "$V" --kid <fleet's kid, 81d62df524ecd4fa> --index-output guard-index.txt --agents ../agents
# sets release, agents_tag (v<V>), guard_image (geo-guard:<V>), guard_licence_kid, guard_registry_repository (ghcr.io/geometerlabs/geo-guard) and
# guard_digest_amd64 / guard_digest_arm64 (the platform manifest digests); prints the index digest for the release notes.
# guard_file_sha256_<arch> (the `docker save` file, used only before the package is public): add --file-sha256 amd64=<hex> --file-sha256 arm64=<hex> if a file is offered.
cd ../agents && git diff bundle/release.json                  # review: no empty value is left except the file hashes when no file is offered
# run the agents tests through the heat wrapper (section 3 step 5; at least bundle's `node --test` and install-script.test.ts), then:
git add bundle/release.json && git commit -m "Pin Geometer <V>: the Guard image by digest"   # on agents main
```

This commit is the one section 9.5 tags. Put the index digest it printed into `agents/releases/<V>.md`, then publish (9.1).

### 9.4 The open repository

```sh
cd geometer-verify && git push
gh run list --repo GeometerLabs/geometer-verify --limit 1                      # its own CI must pass on Ubuntu and macOS
gh release create v<V> --repo GeometerLabs/geometer-verify --target main --prerelease \
  --title "geometer-verify <V>" --notes-file <notes>
```

- Start the notes from the previous release's text:
  `gh release view v<previous> --repo GeometerLabs/geometer-verify --json body --jq .body`.
- Its CI (`.github/workflows/agents-ci.yml`, which runs inside `agents/`) runs the binding tests on Node 26, because Node 24 reads the test folder as a file. That workflow belongs to
  the open repository and checks contributions; it builds and publishes nothing.

### 9.5 The agents repository at a tag

Tag the commit that holds the pin (9.3a, on top of the commit chosen in section 3 and checked in section 6), after the Guard image and the release are public, so the
tag never names an image or a version nobody can get:

```sh
cd agents
git tag -a v<V> <the pin commit> -m "Geometer <V>: the release the agents repository was checked with"
git push origin v<V>
```

- If the agents README or the examples' CI image tag changed in section 3, those commits are part of the tagged commit.
- Builders who track `main` are not affected by the tag; the tag says which commit goes with which `geo`, `geo-guard`
  and Guard image.

### 9.6 The npx package (only when it has changed)

`npx @geometer/init` is published from `packages/init` to npm under the owner's `geometer` account, which owns the
`@geometer` scope (two-factor for publishing; its public email is the company address). It is a package for teams and
companies (plan B58), not part of a builder release (section 1): publish it when `packages/init` changed since the
last publish (`git log -- packages/init` against the version `npm view @geometer/init version` prints), not with every
release. The owner runs the publish, because npm asks for a one-time code:

```sh
cd monorepo/packages/init && node --test test/ && npm pack --dry-run   # code, README and LICENSE only
npm publish --access public --tag latest                              # the owner, with the code from the authenticator;
                                                                      # npm requires a tag for a prerelease, and npx reads latest
npm view @geometer/init version                                       # <V>
```

### 9.7 The website

```sh
cd public-web
cp <OUT>/site/install.sh public/install.sh
# the account page's install command pins the agents tag; copy it from the agents pin (9.3a); tests/servers.test.ts fails while it differs
jq --arg t "$(jq -r .agents_tag ../agents/bundle/release.json)" '.agents_tag = $t' src/data/agents-release.json > agents-release.tmp && mv agents-release.tmp src/data/agents-release.json
node scripts/add-release.mjs <OUT>/release/release.json --date YYYY-MM-DD --channel alpha \
  --highlight "<one line for the collapsed row, at most 120 characters>" --change "<what changed>" --change "<…>"
SITE_ORIGIN=https://geometer.dev npm run build:netlify      # after the Firebase move: npm run build:firebase
npx netlify-cli deploy --dir dist --no-build --prod --message "Geometer <V>"   # after the move: the Firebase deploy in the public-web README
git add public/install.sh src/data/availability.json src/data/agents-release.json && git commit -m "Release Geometer <V>" && git push
```

- Every deploy needs the owner's yes, given for that deploy.
- No `build_docs.mjs` step: the public docs moved to docs.geometer.dev (the `geometer-docs` repository, its own Pages deploy), and geometer.dev/docs redirects there.
- `--highlight` is the one-line summary (at most 120 characters: `add-release.mjs` refuses a longer one) on the release's collapsed row; each `--change` is one line of
  "What changed" (plain words, the claims rules apply). Without them the page falls back to the summary.
- `add-release.mjs` puts the release first on the download page:
  - each file, with its size, digest and signing status, linked to the GitHub release;
  - `SHA256SUMS` and all releases;
  - the requirements and the alpha limits.

  It refuses a version that is already listed. The build's content checks validate the entry and every docs page.
  Releases before 9 November 2026 list a `.dmg`; they stay as they were.
- `main` of public-web holds what is live. Commit after the deploy succeeds.
- Check on production, not on a deploy preview: previews are password-protected and answer 401.
  - `/`, `/downloads` and `/install.sh` answer 200 on geometer.dev; `https://docs.geometer.dev/` and `https://docs.geometer.dev/install/` answer 200 and show `<V>`;
    `https://geometer.dev/docs` redirects there (`curl -sIL -o /dev/null -w '%{url_effective} %{http_code}\n' https://geometer.dev/docs`).
  - `curl -fsSL https://geometer.dev/install.sh | grep DEFAULT_VERSION` shows `<V>`.
  - Every download button answers 200 after the redirect to GitHub.
  - `curl -fsSL https://geometer.dev/install.sh | sh` installs `<V>` (`~/.local/bin/geo --version`), and
    `~/.local/bin/geo-guard --version` prints `geo-guard <V>`.

### 9.7a Streetlist's home on the Operator server

Once streetlist.in's DNS points at the Operator server (`docs/plans/next-phase.md (Owner steps)`, step 10a), Streetlist's static pages are served by that server's Caddy, and a new
Streetlist build reaches it like this (nothing is deployed without the owner's yes for that deploy; before the DNS switch the Firebase deploy in the `streetlist`
repo stays the way):

```sh
cd streetlist && npm run build && node ../agents/bundle/geometer.ts home pack .      # writes streetlist-home-<commit>.json, prints its sha256 (the tree must be committed)
# agents repo: put the sha256, the commit and the https address in bundle/home.json, commit it (review), and the Operator server runs that commit (agents_ref)
# on the Operator server, as the geometer user, from /opt/agents:
node bundle/geometer.ts home install [<file in /srv/geometer/incoming, or the https address>]   # checksum against the pin, every file checked, switched atomically
node bundle/geometer.ts home status                                                          # the commit served and the one pinned
node bundle/geometer.ts home rollback                                                        # if the new build is wrong: back to the one before, in a second
```

- The pin is checked on the server: a file whose sha256 is not the one in `bundle/home.json` is refused, and nothing is changed.
- A build whose `hosting.json` rules (headers, redirects, cache) differ from what the bundle's Caddy settings were written for is refused too: update `pagesSites` in
  `bundle/generate/compose.ts` and `HOME_RULES_SHA` in `bundle/lib/home.ts` first, in a reviewed commit.
- No build tool, npm or git runs on the server: it only reads the one file.
- Check on production: `https://streetlist.in/` answers 200 with the new build's text; `/helpers`, `/helpers/bookings`, `/your-place`, `/operators`, `/privacy`, `/examples/glow-salon` answer 200; `/shops` and `/partners` lead to `/your-place` and `/operators`; a made-up address
  shows the friendly 404; a shop page and `/@handle` still open (the door).

### 9.8 The record and the tag

Record the release, now that it is out:
- a row in the release history below, with the Guard index digest and the agents commit;
- the support matrix's "Downloads" line (`docs/support-matrix.md`): add `<V>` and its date, now that it is published (not in section 3);
- what ran and what was checked, in Explanation §49 (or the release section that follows it);
- anything not done, in Deferred.md.

These commits come after the build, so they are not part of the tagged revision. Then tag and push:

```sh
cd monorepo
git tag -a v<V> <sha from release.json> -m "Geometer <V>"
git push && git push origin v<V>
```

Push the workspace docs (`docs/`) too, if a plan or the launch record changed.

## 10. After publishing

- Feedback arrives as issues on `GeometerLabs/geometer` and `GeometerLabs/agents`. Reproduce each one, fix it, and ship
  the fix as the next `0.1.0-alpha.N`.
- Delete `<OUT>/work` and the local `-arm64`/`-amd64` image tags. Keep `<OUT>/release` until the next release.
- `docker logout ghcr.io`, so no registry credential stays on the machine.
- Confirm nothing is left running or billing: no GCP instances, no qualification processes, no containers from the
  checks.

## 11. If a release is bad

Do not delete the tag or reuse the number. Fix forward with the next `N`, and in the meantime:

- **Website:** revert the public-web release commit and deploy again, which brings back the previous `install.sh` and
  download entry. In a hurry, the host's console can publish the previous deploy (Netlify's Deploys page today).
- **CI image:** point `:alpha` back with `docker buildx imagetools create -t ghcr.io/geometerlabs/geo:alpha
  ghcr.io/geometerlabs/geo:<previous V>`.
- **Guard image:** builders pin a digest, so nothing moves by itself. Tell them the previous digest (the release notes
  and the agents tag of the previous release name it). The image's tag is the release number, so the previous
  release's tag is already there; nothing floating moves.
- **Agents tag:** leave it; tag the fixed commit with the next `N`.
- **GitHub release:** put "Withdrawn: <why>. Use <version> instead." at the top of its notes
  (`gh release edit v<V> --notes-file …`). Remove a harmful file with `gh release delete-asset`.
- Write down what happened in Deferred.md or in the next release's notes.

## Verifying Signatures, SBOMs, and Guard Release Hygiene (ADR-0052 Slice 18)

Before publishing (and after pushing the Guard OCI index in section 9.3), run the Slice 18 release gate and signing checks. These cover Linux tarballs (`geo-<V>-linux-*.tar.gz`) and the `geo-guard` OCI image; macOS signing and notarization remain separate (U21).

### 1. Pre-ship Guard release hygiene (`verify-guard-release.py`)

Audits the release binary/tarballs for `GEO_GUARD_TEST_*` test-hook symbols, verifies `@sha256:...` base-image digest pinning in Dockerfiles, checks `SHA256SUMS` and (when `--require-signatures` is passed) refuses any artifact missing a cosign `.bundle`/`.sig` file or SBOM JSON, and optionally runs `cargo deny`:

```sh
# Lightweight check (also wired into tools/release/early-checks.sh):
python3 tools/release/verify-guard-release.py \
  --dockerfile tools/release/Dockerfile.guard

# Full pre-publish release gate (after signing Linux tarballs):
python3 tools/release/verify-guard-release.py \
  --dockerfile tools/release/Dockerfile.guard \
  --binary <OUT>/work/guard-image-x86_64/geo-guard \
  --binary <OUT>/work/guard-image-aarch64/geo-guard \
  --release-dir <OUT>/release \
  --sbom-dir <OUT>/work/.share-<V> \
  --require-signatures \
  --run-cargo-deny
```

### 2. Sign Linux tarballs, OCI image, SBOM, and SLSA provenance (`sign-release.sh`)

Supports either a held cosign key (`--key cosign.key`) or OIDC keyless signing (`--keyless`). Both modes fail closed if `cosign` is missing or any signing/attestation step fails.

```sh
# Held-key mode: sign Linux tarballs + Guard OCI index digest + CycloneDX SBOM + SLSA provenance
tools/release/sign-release.sh \
  --key /path/to/cosign.key \
  --release-dir <OUT>/release \
  --image "ghcr.io/geometerlabs/geo-guard@sha256:<index digest>" \
  --sbom "<OUT>/work/.share-<V>/sbom-geo-guard.cdx.json" \
  --generate-provenance --version "<V>"

# Keyless OIDC mode:
tools/release/sign-release.sh \
  --keyless \
  --release-dir <OUT>/release \
  --image "ghcr.io/geometerlabs/geo-guard@sha256:<index digest>" \
  --sbom "<OUT>/work/.share-<V>/sbom-geo-guard.cdx.json" \
  --generate-provenance --version "<V>"
```

### 3. Verify signatures and attestations (`cosign` and `sign-release.sh --verify`)

Anyone receiving a release can verify both the Linux tarballs and the digest-pinned Guard OCI image directly with `cosign` (or in one pass via `sign-release.sh --verify`):

```sh
# One-shot verification with a held public key:
tools/release/sign-release.sh --verify \
  --pub /path/to/cosign.pub \
  --release-dir <OUT>/release \
  --image "ghcr.io/geometerlabs/geo-guard@sha256:<index digest>" \
  --sbom-type cyclonedx --verify-provenance

# Direct cosign commands (held public key):
cosign verify-blob --key cosign.pub \
  --bundle "geo-<V>-linux-x86_64.tar.gz.bundle" \
  "geo-<V>-linux-x86_64.tar.gz"

cosign verify --key cosign.pub \
  "ghcr.io/geometerlabs/geo-guard@sha256:<index digest>"

cosign verify-attestation --key cosign.pub --type cyclonedx \
  "ghcr.io/geometerlabs/geo-guard@sha256:<index digest>"

cosign verify-attestation --key cosign.pub --type slsaprovenance \
  "ghcr.io/geometerlabs/geo-guard@sha256:<index digest>"

# Direct cosign commands (OIDC keyless — always pin both identity and issuer):
cosign verify-blob \
  --bundle "geo-<V>-linux-x86_64.tar.gz.bundle" \
  --certificate-identity "<signer-identity>" \
  --certificate-oidc-issuer "https://token.actions.githubusercontent.com" \
  "geo-<V>-linux-x86_64.tar.gz"

cosign verify \
  --certificate-identity "<signer-identity>" \
  --certificate-oidc-issuer "https://token.actions.githubusercontent.com" \
  "ghcr.io/geometerlabs/geo-guard@sha256:<index digest>"

cosign verify-attestation --type cyclonedx \
  --certificate-identity "<signer-identity>" \
  --certificate-oidc-issuer "https://token.actions.githubusercontent.com" \
  "ghcr.io/geometerlabs/geo-guard@sha256:<index digest>"
```

A valid signature proves the artifact or attestation was signed by that key or identity and was not altered afterwards; it does not by itself widen Guard's qualification scope beyond ADR-0052 §9.

## Release history

| Version | Date | Tagged revision | Requalification | Notes |
| --- | --- | --- | --- | --- |
| `0.1.0-alpha.1` | 24 October 2026 | `1362d228` (the Linux files and the image report `05d3f81d`, the same code; see section 3) | whole tree at `7585ea44` (180 GCP runs and the macOS cases), then 14 cases after the polish merge; 9 deferred (D52) | [agents/releases/0.1.0-alpha.1.md](https://github.com/GeometerLabs/geometer/blob/main/agents/releases/0.1.0-alpha.1.md); shipped the Desktop app as a `.dmg` |
| `0.1.0-alpha.2` | 30 October 2026 | `9d2daf6bf3c7` | GCP runs q-e1cf267-1029130607 (167 cases) and q-7bb7758-1029174958 (65 cases, after fixes) plus the local macOS cases; exceptions in D67-D69 (Guard stop-then-start race, replay-saving tail, cases not rerun after the evening fixes) | [agents/releases/0.1.0-alpha.2.md](https://github.com/GeometerLabs/geometer/blob/main/agents/releases/0.1.0-alpha.2.md); first release with `npx @geometer/init` on npm; the last with the Desktop app |
| `0.1.0-alpha.3` | 15 November 2026 | `024d74001622` | release gate GCP runs q-7fe423a-1115015005 and q-b62dc4c-1115040635 plus the local shard; after the version bump GCP run q-577acf1-1115080335 (53 cases) and the local shard (11 cases); `geo-qual check` passes on `024d7400` | [agents/releases/0.1.0-alpha.3.md](https://github.com/GeometerLabs/geometer/blob/main/agents/releases/0.1.0-alpha.3.md); first builder release; Guard index `sha256:e8a947af2ef951a97bd98ff8e83cd49a9e880598de2c02866427e667c2f1721d`, built with fleet's production key (kid `81d62df524ecd4fa`); agents tag `v0.1.0-alpha.3` at `346da7b` (the release pin); model gateway image index `sha256:5940ab21f1c10ac3190507bdfb922a5534360c5d7e68ce8d838cc1a6522ded77`; npm not republished (only its version changed) |
| `0.1.0` | 9 December 2026 | `84c2c1378a89` (tag `v0.1.0`; agents tag `v0.1.0` at `ce7ff207`, the release pin) | release gate GCP run q-26d521b-1209050445 (124 cases) plus the local shard; stale cases rerun after the installer-check and export fixes (q-609db6b-1209065556, q-dfe1ca6-1209075116 and local runs); `geo-qual check` passes on `84c2c137`; exceptions D103 (Docker proof) and D104 (R0 and R10 on the runner) | [agents/releases/0.1.0.md](https://github.com/GeometerLabs/geometer/blob/main/agents/releases/0.1.0.md); first full release; Guard index `sha256:37fc973b7f19bf818f2c035b392399a7a3d784d9eba53169d05a6109dbb42ad7` (licence kid `81d62df524ecd4fa`), model gateway index `sha256:7a49bb6b37cffc856e756a955645e970362c2a7d620a4c74836eabdb40a6bfe4`, CI image index `sha256:44c68496afd0a8d52e1883d9d84a919d39012211897d350093fe5ecc6f2ee3b6` (`:0.1.0` and `:latest`); GitHub release is a draft until all six products are published |
| `0.2.2` | 26 December 2026 | `adb2b8320c33` (tag `v0.2.2` only in `GeometerLabs/geometer`) | no release gate; `tools/release/check-install.sh`: 78 checks passed on macOS arm64, Alpine arm64 and Debian x86_64 | [agents/releases/0.2.2.md](https://github.com/GeometerLabs/geometer/blob/main/agents/releases/0.2.2.md); first installer with Studio, the same `geo` and `geo-verify` as npm 0.2.2; Apache-2.0; `geo-model-gateway` is no longer in the files; no new images, `ghcr.io/geometerlabs/*` stay at `0.1.0` |
| `0.2.3` | 26 December 2026 | `77b2585fa17c` (tag `v0.2.3` only in `GeometerLabs/geometer`) | no release gate; `check-install.sh`: 81 checks passed; `check-images.sh`: 46 checks passed on arm64 and x86_64; Guard's tests: 282 passed | [agents/releases/0.2.3.md](https://github.com/GeometerLabs/geometer/blob/main/agents/releases/0.2.3.md); first images from GitHub's build, with a signed provenance: Guard index `sha256:3cbfd33738522c5a8ec3896595d5b7a64f8edf66717a3c572e9d7273f172fac3` (licence kid `81d62df524ecd4fa`), CI image index `sha256:5e047d4156ee94d20569b0b06fd82e9ab2ee5124ba40d034a4ae3e27540b9eb6`, also `latest`; `geo-model-gateway` stays at `0.1.0`; no folder names of the build computer in `geo` |
| `0.2.4` | 27 December 2026 | `233cd1d6f0bb` (tag `v0.2.4` only in `GeometerLabs/geometer`) | no release gate; five ADR-0072 qualification cases passed (including live Docker PostgreSQL `R15-primitives-pg-durable`); `check-install.sh`: 81 checks passed; `check-images.sh`: 46 checks passed on arm64 and x86_64 (including `0.2.3` v7 → `0.2.4` v8 SQLite upgrade); Guard's tests: 286 passed | [agents/releases/0.2.4.md](https://github.com/GeometerLabs/geometer/blob/main/agents/releases/0.2.4.md); ADR-0072 durable authority primitives (leases, vector budgets, freshness checks, category pauses, fallback routes, passkey/Ed25519 hardware approvals); Guard index `sha256:a9a84d13a13cfa323b105eed3399be05dc01b29f98b31edcf50a3dca6b39a9f0` (licence kid `81d62df524ecd4fa`), CI image index `sha256:df9cf66550db256b542df8cabc160996c4b9022a02514c96fbc1d7158985371f`, also `latest`; `geo-model-gateway` stays at `0.1.0` |
| `0.2.5` | 30 December 2026 | `86fc5abc582d` (tag `v0.2.5` only in `GeometerLabs/geometer`) | no release gate; 4 adversarial integration audit iterations (final pass `0 P0, 0 P1`); 16/16 cross-product acceptance journeys passed against staged `0.2.5`; `check-install.sh`: all checks passed on macOS arm64, Alpine arm64, and Debian x86_64 (including `0.2.4` → `0.2.5` upgrade and rollback); `check-images.sh`: all checks passed on arm64 and x86_64 | [agents/releases/0.2.5.md](https://github.com/GeometerLabs/geometer/blob/main/agents/releases/0.2.5.md); Continuous Agent Assurance (`geo assurance`), cryptographic `geo bench` reproducibility bindings (`spec_sha256`, `dataset_sha256`, `execution_config`), live DeepInfra benchmark & executable baselines, BYOC lifecycle, and `@geometer/cli@0.2.5` published on npm; Guard index `sha256:af7e0ff9e7c2bceb45504f34aeff22851e0eb521572b44d8e04bf55ff976fd93` (licence kid `81d62df524ecd4fa`), CI image index `sha256:9258bebd6c3ebf04c5bc84d041a0f2caa27ec970c884a59df61ede1e9ffd14af`, also `latest`; `geo-model-gateway` stays at `0.1.0` |
| `0.3.0` | 2 January 2027 | `493f275b4035` (tag `v0.3.0` only in `GeometerLabs/geometer`) | no release gate; `190/190` `geo-cli` tests and `47/47` `geo-charter` tests passed; `16/16` cross-product acceptance journeys passed against built `0.3.0`; `check-install.sh`: all checks passed on macOS arm64, Alpine arm64, and Debian x86_64 (including `0.2.5` → `0.3.0` upgrade and rollback); `check-images.sh`: all checks passed on arm64 and x86_64 (`gh attestation verify` passed for both images) | [agents/releases/0.3.0.md](https://github.com/GeometerLabs/geometer/blob/main/agents/releases/0.3.0.md); zero-Docker `geo challenge double-refund` with independent wire/ledger verification, benchmark baseline omission without `--baseline-cmd` and structured-input parity, `G1 — Declared` `geo demo` separation, `geo skill`, `geo map`, `geo effects`, Stage-1 `geo check --affected`, and `@geometer/cli@0.3.0` published on npm; Guard index `sha256:d3838692ed34b294b68f69c679b8370861e22e25b3572721a7f0ec6d719d6301` (`amd64` `sha256:09856dda50531e575634f76ca525ead166bdf12a141802f734e13d2c1e07338f`, `arm64` `sha256:ffaf4537a8b652512224c825508dbb776bd07bc5bc225d56332e4ebba67a7633`), CI image index `sha256:4d8939723784a1df9f4744f3ca31dea1146adc54cbafd2214bacc5e8885d8cc1`, also `latest`; `geo-model-gateway` stays at `0.1.0` |

The first `alpha.3` was shelved on 3 November 2026; the `0.1.0-alpha.3` above is the first builder release under this runbook. On 15 November 2026 the owner removed `alpha.1` and `alpha.2` from geometer.dev and docs.geometer.dev: they were a different product (the Desktop app and the workspace). Their GitHub releases stay.
