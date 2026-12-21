# ADR-0043: Distribution: links from other sites, browser evidence, a Linux verifier and a support matrix

**Superseded in part by [ADR-0065](0065-remove-workspace-app-releases-for-builders.md) (9 November 2026):** the browser and Desktop parts no longer apply (there is no workspace or app); the static Linux `geo-verify` and the support matrix check stay, and the matrix has lost its Desktop and browser rows.

Status: accepted, 17 October 2026 (plan package M7, the parts that can be built and run without an Apple Developer
account; gates R10 and R13). Implemented in `crates/geo-host/src/open.rs` (the guard),
`apps/web/e2e/06-signin-from-another-site.spec.ts` and its global setup and reporter,
`tools/release/build-verifier.sh`, `tools/release/build.sh`, `tools/release/verifier_linux.py`,
`tools/release/check_support_matrix.py`, `docs/support-matrix.md` and `qualification/cases/dist.toml`.
Written up in [Explanation section 44](../Explanation.md#44-distributing-geometer-what-runs-where-and-what-the-evidence-shows);
limits in [Deferred D47](../Deferred.md#d47--distribution-limits-adr-0043).

## Context

Four things stood between the free Desktop and command-line product and something a stranger could be given.

1. **The sign-in link did not work from a web page.** The owner's testing on 13 October found that opening the
   printed one-time link from Slack, a GitHub issue or a docs page showed only
   `{"error": "requests from other sites are refused"}`. The workspace server refused every request a browser marked
   `Sec-Fetch-Site: cross-site`, and a click on a link in another site's page is exactly that, even though it only
   loads a page. Typing the link, or opening it from a terminal, sends `none` and worked, which is why no earlier test
   caught it.
2. **The browser suite had not been run since the navigation changed.** Deferred D23 recorded that the Playwright
   suite was edited and never run, and the last full run (1 October, on the runner) predates the 13 October workspace
   changes. Nothing recorded which browser had driven it.
3. **The standalone verifier existed for macOS arm64 only** (Deferred D27). A person or a build machine that wants to
   check an evidence export on Linux had to build it from source.
4. **Nothing said what had actually been run where.** The plan asks for a release support matrix, and signing and
   notarization, which need a paid Apple Developer account that the owner has not approved.

## Decision

1. **A page load from another site is allowed; nothing else is.** A request marked cross-site is served only when it
   is a top-level navigation to a page of the workspace: method `GET` or `HEAD`, `Sec-Fetch-Mode: navigate`,
   `Sec-Fetch-Dest: document`, a path outside `/api/`, no `Upgrade` header and no `Sec-Purpose` or `Purpose` header
   (a prefetch). The API, scripts, fetches, images, frames, form posts, socket upgrades and prefetches from another
   site stay refused, and the `Origin` and `Host` checks, the JSON-only writes and the credential checks are
   unchanged. A page that only loads static files cannot change anything, so allowing it keeps the protection
   against requests forged from another site: a site can link to Geometer, and it still cannot make Geometer do
   anything.
2. **A request another site started does not use the one-time code.** When a cross-site page load carries a sign-in
   code, the server answers with a short page ("Opening Geometer") whose meta refresh (and visible link) goes to the
   same address. That second request starts from the workspace's own page, so it is `same-origin`; it exchanges the
   code, sets the `HttpOnly; SameSite=Strict` cookie and redirects. Reasons: the cookie is then set in the context
   every browser accepts and never depends on a browser's rules for cookies set during a cross-site redirect chain
   (only Chromium was run); a speculative load of the link cannot use up the code before the person opens it
   (prefetches are refused outright, and a load that stops at the short page leaves the code unused); and the code stays
   single-use and valid for ten minutes as before. A malformed code is not echoed into a page.
3. **A refused page load gets a page.** When the request is a browser's page load (`Sec-Fetch-Dest: document` with
   mode `navigate`), every refusal of the guard (another site, wrong address, not from the workspace page, not signed
   in) is a small page that says what happened, that nothing was changed, and what to do (use the link Geometer
   printed or open the app; run `geo open` again for a new link). Every other request keeps the JSON `error`, which
   the web app and local tools read. The pages contain only constant text, no code and no token, and carry the same
   security headers.
4. **The browser evidence records its browser and is run on the Mac.** The Playwright global setup launches the
   browser once and writes `browser.json` (name, version, headless, Playwright and operating system versions, Docker
   server) into the qualification run folder, and the reporter puts it first in the report. A new spec file drives
   the sign-in link from a page served on `localhost` (a different site from `127.0.0.1`: "site" ignores the port, so
   another port of `127.0.0.1` would be same-site and would not reproduce the bug) and asserts what the host really
   received. New cases: the guard with raw requests (`R10-signin-link-guard`, which the runner can run), the browser
   spec alone (`R10-signin-link-browser`) and the whole suite on the Mac (`R10-browser-workspace-macos`). The older
   `R10-workspace-e2e` case is unchanged and keeps running the same suite on the runner.
5. **The Linux verifier is a separate, digest-listed release artifact.** `tools/release/build-verifier.sh` builds
   `geo-verify` as a static musl executable for `x86_64-unknown-linux-musl` and `aarch64-unknown-linux-musl`, through
   the cross-compile setup the embedded gateway already uses (the bundled `rust-lld` linker from `.cargo/config.toml`
   and `CC_<triple>` pointing at `tools/zig-cc-musl.sh` when zig is installed). `geo-verify` has no C dependency
   today, so the compiler is configured but not needed; that is stated rather than hidden. `build.sh` calls it and
   lists both files, their sizes and digests in the release record beside the tarball's digest, and the script also
   writes a `.sha256` per file, a `SHA256SUMS` file and a `verifiers.json`. The files are not added to the adapter
   bundle manifest: that manifest is what the macOS host checks at every start, `PROGRAMS` is the set of programs it
   runs, and a Linux executable is something a person copies to another machine, not something this host runs.
   The installed-candidate cases skip the extra build (`GEO_SKIP_LINUX_VERIFIERS`). Windows is not built.
6. **The Linux verifier is checked on a macOS export in containers.** `R13-verifier-linux` builds through `build.sh`,
   checks digests (the system `shasum`, a hash computed by the check and the record) and the ELF headers (right
   architecture, no dynamic loader, no build path), makes an export on the Mac with the candidate's own `geo`, records
   the macOS verifier's verdicts, and runs each Linux build in a container with no network, a read-only root file
   system, a non-root user and no capabilities, comparing its JSON report with the macOS one. x86_64 runs under the
   Docker virtual machine's emulation and is labelled so.
7. **The support matrix is a document with a checker.** `docs/support-matrix.md` has one cell per flow and platform
   with exactly three labels: Supported (a built or installed piece ran on that platform; links), Source only (built
   from source and exercised there; links; not a support claim) and Not tested (no links). `R13-support-matrix` reads
   the file and fails when a labelled cell has no link to a passing committed run, when a Not tested cell links to
   anything, or when a link points nowhere.
8. **Signing and notarization are not attempted.** They need a paid Apple Developer account, which is the owner's
   decision. The candidate stays ad-hoc signed and the release record says `signed: false, notarized: false`.
   [Deferred D47](../Deferred.md#d47--distribution-limits-adr-0043) says where the release scripts would sign and
   what the check would verify once an account exists.

## Consequences

- A person who pastes the printed link into a chat or an issue can click it there. A link to anything else under
  `/api/` from another site is refused with a page that says why.
- Every cross-site page load of a sign-in link costs one extra, very short page. The sign-in cookie is set by a
  same-origin request.
- The browser suite now exists as evidence on the machine that builds the release, with the browser recorded. It
  drives Chromium only.
- A Linux machine, or a CI job, can verify an evidence export from a file it can check against the release record.
  The record and the files are not signed, so a replaced file plus a replaced record would not be noticed.
- The matrix can say "not tested" without embarrassment, and it cannot quietly say "supported" without a passing run.
- Release builds take two more cross-compiles (not timed on their own; the whole `R13-verifier-linux` run, which includes a candidate build, took about four minutes) unless skipped.
- The guard now has two more constants of behaviour that a change to the headers browsers send could affect:
  `Sec-Fetch-Mode` and `Sec-Fetch-Dest`. A browser that sends none of the `Sec-Fetch-*` headers is treated as it
  always was (not cross-site), so such a browser still signs in directly.

## Source and evidence

Cases in [`qualification/cases/dist.toml`](../../qualification/cases/dist.toml): `R10-signin-link-guard`,
`R10-signin-link-browser`, `R10-browser-workspace-macos`, `R13-verifier-linux`, `R13-support-matrix`. All are
implementer-written and run on the developer's Mac, so they are not independent evidence.

## Reconsider when

- A browser other than Chromium is run and the sign-in fails there, or a browser stops sending `Sec-Fetch-*`.
- An Apple Developer account is approved (then sign and notarize; see D47).
- A Linux or Windows build of the whole product is wanted (then the verifier joins the real installers and the
  matrix gains columns that have builds).
- The verifier gains a C dependency (then the zig compiler stops being optional for the Linux builds).
