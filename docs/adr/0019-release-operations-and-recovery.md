# ADR-0019: Installed candidates, versioned stores and automatic recovery

Status: accepted, 29 September 2026. Implemented in `tools/release/`,
`crates/geo-artifacts/src/{lib,upgrade}.rs`, `crates/geo-host/src/{home,bundle,doctor,retention}.rs`,
`crates/geo-host/src/app/{disk,jobs}.rs` and the `geo` CLI (`doctor`, `gc`, `rollback`, `bundle`).
Evidence is [r13.toml](../../qualification/cases/r13.toml). Builds on
[ADR-0003](0003-local-artifact-publication.md) (publication order and `reconcile`) and
[ADR-0014](0014-desktop-workspace-and-ci.md) (checks as durable background work, the shared home).

## Context

R13 asks for installed candidates that upgrade and roll back, and for useful outcomes when
the disk is full, a worker is stale, evidence is corrupted, a check is cancelled or a
dependency does not match. Geometer's rule for this pass is that none of it may need the
person to learn Geometer's concepts or run manual steps: install, upgrade, recovery and
cleanup happen by themselves and say what happened in plain words; when a decision is
needed it is one plain step. Signing needs a paid Apple Developer account that the owner
has not approved, and the only host/worker platform exercised is macOS arm64 with Docker
Desktop.

## Decision

- **A candidate is a directory, installed beside the others.** `tools/release/build.sh`
  builds a candidate (the version is compiled in from `GEO_CANDIDATE`), packages `geo`,
  the adapter bundle, notices and SBOMs, and the installer scripts into a tarball; with
  `--desktop` it also builds the unsigned Tauri `.app` (ad-hoc signed only, which Apple
  silicon requires) and a `.dmg` made with `hdiutil`. `install.sh --prefix P` copies a
  candidate to `P/lib/geometer/<candidate>/`, verifies it, then switches the `current`
  symlink; the previous candidate stays installed, so a rollback is a symlink switch plus
  restoring the records. The installer writes only under the prefix, refuses system
  prefixes and refuses to run as root. Tests install only into scratch prefixes.
- **The adapter bundle is versioned and verified at startup.** It is what an installed
  candidate places into sandboxes: the static Linux gateway, the service recipes and the
  image catalog, with a manifest of sha256 digests written by the program itself
  (`geo bundle emit`), so the manifest cannot disagree with the program that produced
  it. At startup, and before every check, the host checks the candidate named in the
  manifest, every file's digest, and that the manifest agrees with the copies embedded in
  the program. A mismatch is a dependency mismatch: it is refused in one sentence with the
  fix. `geo doctor` restores damaged bundle files from the embedded copies, which is safe
  because the program defines them. A build with no bundle beside it (cargo, tests)
  checks nothing.
- **The store and the home carry versions.** The store format is SQLite's
  `PRAGMA user_version`: 1 is the baseline (a store written before versioning is adopted
  by stamping it), 2 adds `objects.verified_ms`, a `quarantine` table and an index. Steps
  only add, run one transaction at a time and re-read the version under the write lock.
  A newer store is refused inside `Store::open`, so no entry point (worker, heartbeat,
  server) can use it. `<home>/layout.json` versions the directory layout the same way.
- **Upgrades back up first, roll back by restoring.** `Home::open` makes the upgrade
  itself: it takes the home to itself (an exclusive lock; a running older process makes
  it ask the person to close it), copies the database aside with `VACUUM INTO` (safe in
  WAL mode) and only then migrates. If the copy fails (for example, no disk space) nothing
  is changed. Evidence files are immutable and content-addressed, so they are not copied;
  retention keeps whatever the newest backup lists. `geo rollback` (called by
  `install.sh --rollback`) puts the backup back and sets the newer records aside, never
  deletes them, and records made with the newer version are not merged back. There is no
  down-migration.
- **Recovery is automatic and reported.** The host recovers what it can when it starts
  (a check whose worker died is marked interrupted, its campaigns and unfinished runs
  are set aside, and its containers, networks and images are removed by ownership label)
  and `geo doctor` runs every check on demand and repairs what is safe: bundle files,
  damaged evidence (moved to `store/quarantine`, marked unavailable, with the affected
  checks and problems named), stale workers, leftover containers, old backups and
  retention when the disk is low. What only the person can do is one sentence, such as
  "Start Docker". Before a check starts the host refuses, in words and before creating any
  record, when the bundle does not match, the disk is below the minimum, Docker is absent
  or not running, or Docker is older than 24.
- **A full disk is a plain outcome.** The gate refuses a check when free space is below
  `GEO_MIN_FREE_BYTES` (1 GiB by default). A disk that fills up during a check is
  mapped from SQLite's and the file system's errors to "the disk is full"; a 4 MB reserve
  file in the home is released so the final record can still be written.
- **Retention keeps what matters and says what it freed.** By default: the newest 20
  checks per project; a campaign behind a problem that was found or a check that was kept
  is never cleared; evidence goes only when nothing names it, it is over an hour old and
  the newest backup does not need it; old backups, set-aside records and quarantined
  files go by age. `geo gc` applies it (`--dry-run` says what it would do) after the
  existing ownership cleanup, and a worker runs it after a check at most once a day.
- **Licenses are a build gate.** `cargo deny check licenses` (an allow-list), `cargo about`
  (notice texts), the npm license metadata of `apps/web`'s production dependencies and
  `cargo cyclonedx` (SBOMs) run in `tools/release/notices.sh`; an unlisted or unknown
  license stops the build. THIRD_PARTY_NOTICES and the SBOMs ship in the candidate.

## Consequences

- Upgrade, rollback and recovery need no concepts from the person, and each outcome is
  testable against a real installed candidate (the two-candidates and recovery cases).
- Rolling back loses the newer version's results from view (they are set aside, not
  deleted), and re-upgrading does not merge them back. That is stated in the outcome text.
- The bundle's manifest can be regenerated from the program, so it detects damage and
  mismatched pieces, not a malicious replacement of both program and bundle: that is
  what signing would add and is not done (Deferred D22).
- Only the newest backup protects evidence from retention; two versions back is not
  recoverable after a sweep.
- Docker Desktop is the only exercised runtime and its license terms are not open
  source, so the open-source runtime clause of the local-runtime requirement (Q45) is
  not met. Colima or Docker Engine were not exercised.

## Reconsider when

- an Apple Developer account is approved (sign, notarize, and re-run the installed
  candidates from a notarized download);
- a second platform or an open-source container runtime is claimed;
- an auto-update channel is added (it would need signatures the installer verifies);
- store steps must rewrite existing data (a down-migration or a longer-lived backup
  chain would then be needed).
