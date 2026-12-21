# ADR-0024: Shipping Guard and Prove in the installed product

Status: accepted, 29 September 2026 (R13 release work extended to R15/R16). Implemented in
`crates/geo-host/src/{bundle.rs,guard.rs}`, `apps/cli/src/main.rs` (`geo bundle emit --program`),
`apps/desktop/src/main.rs` (`--geo-emit-bundle`), `tools/release/{build.sh,install.sh,uninstall.sh,notices.sh,rel.py,two_candidates.py,guard_prove_installed.py}`.
Evidence: `R13-installed-guard-prove` and `R13-two-installed-candidates` in
[r13.toml](../../qualification/cases/r13.toml). Builds on [ADR-0019](0019-release-operations-and-recovery.md) (the
verified adapter bundle), [ADR-0020](0020-guard-runtime.md) (Guard is its own process) and
[ADR-0021](0021-prove-evidence-ledger.md) (the standalone verifier).

## Context

A release candidate carried `geo` and the Desktop app but not `geo-guard` or `geo-verify`. In an installed
app "Start watching" reported that Guard's program was not found, and a saved evidence pack told the person to run
a verifier they did not have. The user's rule is that an installed product works with no manual steps.

## Decision

1. **The two programs are artifacts of the adapter bundle**, not loose files: `programs/geo-guard` and
   `programs/geo-verify` beside the gateway and recipes, in `bundle.json` as `kind: "program"` with digest and size,
   emitted by the packager (`geo bundle emit --program NAME=FILE`; the Desktop's `--geo-emit-bundle`). One place
   serves the CLI install and the .app, and the startup verification that already covers the bundle covers them.
2. **The host resolves Guard by, in order:** `GEO_GUARD_BIN`; the bundle's program, re-checked (candidate, digest)
   just before it is started; beside the running program (a dev tree); the PATH. A missing or changed program is
   refused in words, with the fix. An install whose manifest does not list it says so.
3. **Programs are not embedded** in `geo` (unlike the gateway and recipes): the checker cannot contain the bytes it
   checks, and embedding the verifier would defeat its purpose as an independent implementation shipped separately.
   Consequence: `geo doctor` cannot restore them; it says to install again and leaves the entry listed.
4. **The installer links `geo-guard` and `geo-verify` onto `<prefix>/bin`**, removes a link the version it goes back to
   does not ship, and the uninstaller removes them and **stops the Guards the install started** (only processes
   whose command is `geo-guard`), because with the install gone nothing can manage them.
5. **Upgrade and rollback do not touch Guard or Prove state.** It lives under the home (`guard/`, `evidence/`)
   outside the artifact store that migrates and rolls back; a running Guard is never stopped by either. A rollback to a
   candidate without Guard leaves the state in place, unmanaged by that candidate.
6. **No supervision is added.** No LaunchAgent or login item: it would write outside the prefix. A crashed Guard stays
   down until started again. Recorded in D27.
7. **Release scripts keep building older source trees** (the pinned previous candidate): programs and their SBOMs are
   built only when the source has them.

## Consequences

- Installed Guard and Prove work from a fresh install with no environment variable: shown by driving the installed
  Desktop app and the installed CLI in a scratch prefix.
- The manifest detects damage and mismatch, not a deliberate replacement of program and manifest together (unsigned,
  D22). An attacker who can rewrite the install can also replace Guard; this does not change the threat model.
- A rolled-back host cannot see a Guard it no longer has commands for; the running Guard is still reachable by its
  admin credential and by the newer candidate after upgrading again.
- Adding another shipped program is one entry in the build script's list, the installer's link list and the docs.

## Reconsider when

Signing exists (verify signatures, not digests); a supervisor is wanted (LaunchAgent with consent); Guard gains a
schema migration (then upgrade must migrate or refuse its store, like the artifact store); a second platform is built.
