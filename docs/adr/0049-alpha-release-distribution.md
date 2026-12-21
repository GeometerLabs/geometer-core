# ADR-0049: The first public alpha: unsigned binaries, an open verifier, no telemetry

Status: accepted, 24 October 2026: `0.1.0-alpha.1` is published (GitHub release
https://github.com/GeometerLabs/geometer/releases/tag/v0.1.0-alpha.1, the image `ghcr.io/geometerlabs/geo:0.1.0-alpha.1`,
https://geometer.dev/downloads and https://geometer.dev/docs). Procedure for each release:
[release runbook](../release-runbook.md). Plan:
[alpha release](../../../docs/old_archive/plans/alpha-release.md) in the workspace docs. Follows
[ADR-0043](0043-distribution-and-support-matrix.md) (distribution and the support matrix) and
[ADR-0048](0048-earned-autonomy-workspace.md) (the workspace being released).

## Context

The owner decided on 23 October to publish an alpha that anyone can download from geometer.dev, then test it with
public repositories and fix what a user meets. The company is not registered yet, so there is no organisation Apple
Developer account, and a personal one would put a personal name on the app. The engine stays closed source; people
get binaries and Docker images. The parts that let anyone check Geometer's records without trusting it (the verifier
and the evidence and contract schemas) are to be open. Feedback comes through GitHub Issues; nothing is collected
from the app. The website is already on Netlify at geometer.dev, deployed by uploading a built zip.

## Decisions

1. **One version for everything.** `0.1.0-alpha.1` names `geo`, `geo-guard`, `geo-verify`, the Desktop app, the
   files and the image tag. Later alphas are `0.1.0-alpha.N`.
2. **Unsigned, and said so.** The disk image and the binaries are not signed or notarized. The release record says
   `signed: false, notarized: false`; the README, the download page and the release notes say how to allow the app
   once (System Settings, Privacy & Security, Open Anyway, or removing the quarantine attribute). Signing waits for
   the company's registration and an organisation enrolment (Deferred D47 says where the release script signs).
3. **What ships.** macOS on Apple silicon: the app (`.dmg`) and a terminal tarball. Linux x86_64 and arm64: static
   terminal tarballs, with the workspace opened in a browser by `geo open`. A CI image `ghcr.io/geometerlabs/geo`
   that runs `geo` against the host's Docker. A one-line installer (`curl … | sh`) that checks each download's
   SHA-256 against the release's `SHA256SUMS` before installing for one user without administrator rights. Not
   shipped: Intel Macs, Windows, a Linux desktop app, a production Guard image, Homebrew, npm or PyPI packages.
4. **Where files live.** A public, binaries-only repository `GeometerLabs/geometer` holds the README, the alpha
   terms, release notes and issue templates; its GitHub Releases hold the files and checksums. The website's download
   page lists each release from `availability.json` (channel `alpha`) and links there.
5. **The open repository is an export, not a fork.** `GeometerLabs/geometer-verify` (Apache-2.0) is produced by
   `tools/release/export_open.py` from an explicit allow-list (the verifier crate, the contract crate, the schemas,
   generated bindings, vectors and their tests) with a leak check that fails on any other file or any reference to
   closed code, private infrastructure or local paths. The monorepo stays the source of truth; each release
   re-exports.
6. **No telemetry.** The app sends nothing about the person or the project. Help ends with "Report a problem",
   which opens the issue chooser in the person's browser (the Desktop window hands only Geometer's own pages to the
   browser and still refuses every other address).
7. **Publishing is gated.** Releases are created as drafts; the owner gives the go after the release check in the
   plan (download in a browser, allow the unsigned app, a first check; the terminal installer on macOS and Linux; the
   image's `geo ci`; the open repository from a fresh clone; every link on the download page).

## Consequences

- Every Mac user meets one extra step on first open, and some will stop there. The words for it are in three places
  so they are found.
- Without telemetry, what we learn comes from issues and from the owner's own sessions; the launch plan's adoption
  measures stay manual for the alpha.
- The open repository must be re-exported for each release that changes the verifier or a schema; the leak check
  runs each time.
- Linux users get the browser workspace only; the Desktop app is macOS only.
