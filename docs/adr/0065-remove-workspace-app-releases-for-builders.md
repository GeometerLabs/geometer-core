# ADR-0065: Remove the workspace app; releases serve the builder flow

Status: **accepted (9 November 2026), owner's decision.** It supersedes the Desktop and web-workspace parts of
[ADR-0014](0014-desktop-workspace-and-ci.md), [ADR-0047](0047-desktop-design-language.md) and the workspace screens of
[ADR-0048](0048-earned-autonomy-workspace.md); their host services stay. No qualification case was run for this change
(see "Requalification"). What is left open is in [Deferred](../Deferred.md) D86.

The owner, 9 November 2026: "Old workspace code: remove. Our business direction is largely fixed. But keep aspects that
will be needed for builder flow. They will have a local interface, right? That means the releases will go into builder
flow." And, on releases: "there should not be any CI/CD for now".

## Context

Until 3 November the product was an engine with a workspace app for evaluating agents. On 3 November the business moved
to agents for local shops, sold through builders and partners; the workspace was frozen and the alpha.3 release shelved.

**What the workspace is** (tracked lines at `4fc4bae7`):

| Folder | Files | Lines | What it is |
| --- | --- | --- | --- |
| `apps/web` | 146 | 35,992 | The React workspace (`geometer-web`): 19 screens, the earned-autonomy rooms and trust file, vitest and axe tests (28,792 lines in `src/`), Playwright suites (`e2e/` 960, `e2e-design/` 3,858), its own `package-lock.json` (2,158) |
| `apps/desktop` | 17 | 8,161 | The Tauri shell (`geometer-desktop`): 155 lines of Rust that run `geo_host::open` in process with a native folder picker, its own `Cargo.lock` (6,404) and `package-lock.json` (247), icons |

**What depends on them**, found by reading the tree:

- **`crates/geo-host`.** `build.rs` embeds `apps/web/dist` into every binary that links geo-host. `geo_host::open` (2,483
  lines with its two route files) is two things: the shell of the workspace (static files, the Desktop's native folder
  picker, the browser terminal over a WebSocket, clips) and a loopback JSON API over the host's services. `app::terminal`
  (72) and `app::clip` (421) are reached only from the shell. The rest of `geo_host::app` is shared with `geo ci`,
  `geo mcp` and the CLI and stays.
- **The loopback API is load-bearing outside the workspace**:
  - the R13 installed-distribution scripts drive the installed `geo` through it (`relbase.Server` runs `geo open
    --port 0`): `recovery_check.py` (R13-recovery), `two_candidates.py`, `installed_ui.py`'s restart parity,
    `guard_prove_installed.py` (through the Desktop app's copy of it) and `linux_runner.py` (the Linux runner and image
    cases);
  - seven geo-host test files (`server`, `authority`, `trust`, `compare`, `assessment`, `model_setting`, `geo_command`)
    and the required cases R10-app-services and R10-signin-link-guard test host services through it;
  - `geo mcp` starts one for links into the workspace and calls `open::start_problem_check` for `check_fix`.
- **`apps/cli`.** `geo open` serves the workspace; the hidden `geo app worker` runs checks the server starts (the
  API needs it). `geo status`, `geo practice`, the help groups and `geo mcp` point people at `geo open`.
- **`packages/init`** looks for `geo` inside `Geometer.app` as well as on the PATH.
- **Qualification.** 14 cases test only the web screens or the Desktop (13 required, in R10, R15, R16, R18 and R19, and
  `D1-suggestion-web`). Three required R13 cases build the Desktop app (`two_candidates.py`, `guard_prove_installed.py`,
  `installed_ui.py`) and one expects web and Desktop SBOMs (`license_check.py`). The GCP runner's placement lists the web
  cases and its image installs Playwright for `apps/web`.
- **Release tooling and runbook.** `build.sh`, `build-linux.sh`, `release.sh` and `relbase.ensure_web` build `apps/web`
  when its `dist` is missing, so **the Guard image's own build (runbook 9.2a then, 9.3 now, through `build-linux.sh` and
  `notices.sh`) depends on the web workspace today**. `notices.sh` adds `apps/web`'s npm notices and `sbom-web`,
  `build.sh --desktop` makes the `.dmg`, `install.sh` copies the app, `check_version.py` checks three Desktop manifests.
- **Not affected:** root `package.json` (its one workspace is `contracts/ts`), the root `Cargo.toml` members and
  `Cargo.lock` (the Desktop has its own workspace and lock), `toolchains.lock` (Node stays for fleet, the init package and
  the contract bindings), `apps/fleet`, `apps/model-gateway`, Guard, geo-verify, the contract bindings.
  `provenance/ports/workbench-desktop-ui.json` names six ported files in `apps/web` and one host function that stays.

**What the builder flow needs from this repository**, checked against the `agents` repository:

- Builders' local interface is the agents repository's own **panel** (`bundle/panel`, zero dependencies) and its
  **`geometer` CLI**, plus the **Claude Code plugin** (`plugin/`), whose MCP calls the bundle and the panel. None of them
  talks to `geo open` or uses anything in `apps/web`.
- **Guard**: deploy bundles pull `ghcr.io/geometerlabs/geo-guard`, pinned by index digest.
- **The `geo-guard` program on the builder's machine**: `geometer agent crash-test` (B52) and the plugin's `crash_test`
  run the builder's own agent behind real Guards and find the program through `--guard-bin`, `GEO_GUARD_BIN`, the PATH or
  the loaded image. The `geo` tarballs and `install.sh` put `geo-guard` and `geo-verify` on the PATH.
- **`geo-verify`**: a shop's export is checked with it (`bundle/export/check.ts`, `GEO_VERIFY_BIN`), and the panel tells
  people to run it.
- **`geo`**: the examples in `agents` run `geo check` locally and `geo ci` from `ghcr.io/geometerlabs/geo` in the
  builder's own GitHub Actions; the engine crash test (plan B8; B52 phase 2) runs there or on Geometer's runner.

## Decision

1. **Remove `apps/web` and `apps/desktop`.** The builders' local interface is the open panel; nothing in the builder flow
   uses the workspace, and the panel is deliberately dependency-free.
2. **Remove the workspace's shell from `geo-host`**: the web embedding (`build.rs`, `GEO_EMBED_WEB`, `GEO_WEB_DIR`), the
   static files, the Desktop's folder picker and `shell` label, the browser terminal (`app::terminal`, the WebSocket and
   axum's `ws` feature) and clips (`app::clip`, its routes). `/` answers a short plain page that names the API.
3. **Keep the loopback JSON API and `geo open`, hidden**, as a local API for scripts and the qualification tools. The
   R13 scripts, the Linux runner cases and the geo-host tests above drive the engine through it, and removing it means
   rewriting them onto CLI commands: a separate change (Deferred D86). `geo app worker` stays with it.
4. **CLI:** `geo open` is hidden and no longer opens a browser; `geo status`, `geo practice` and the help no longer
   point at a workspace; `geo mcp` no longer starts a workspace server or prints links into one.
   **`packages/init`** stops looking inside `Geometer.app`.
5. **Qualification**, by ADR-0057's convention for retiring a required case: the 14 web and Desktop cases leave their
   case files and `required_cases` in one commit, each gate's gaps start with a dated "Retired by owner decision" line,
   evidence stays, and no gate's status is edited. `R13-installed-ui-and-restart-parity` is retired too: its restart
   parity (a host property, not a screen) moves to a new required case, `R13-installed-restart-parity`, with no
   evidence yet. `two_candidates.py` and `guard_prove_installed.py` no longer build the Desktop app; the installed Guard
   flow is driven through the installed `geo`'s local API instead of the app's. `license_check.py` expects the CLI,
   Guard and verifier SBOMs only. The GCP placement drops the retired cases.
6. **Release tooling**: no web build, no npm notices or `sbom-web`, no `--desktop`, no `.dmg`, no app in `install.sh`,
   no Desktop manifests in `check_version.py`.
7. **A release is what builders use**, made by hand from the release Mac with the owner's yes for each publish, and
   **no CI/CD**: no GitHub Actions workflow is added for building, testing or publishing.

   | Piece | Why builders need it |
   | --- | --- |
   | Guard image `ghcr.io/geometerlabs/geo-guard`, pinned by index digest | every shop's server runs it |
   | `geo` tarballs (macOS arm64, Linux x86_64 and aarch64) with `geo-guard` and `geo-verify`, `install.sh`, `SHA256SUMS`, `release.json` | the crash test of a builder's own agent needs `geo-guard` locally; `geo check` and `geo ci` for the engine crash test (B8) |
   | CI image `ghcr.io/geometerlabs/geo` | `geo ci` in the builder's own GitHub Actions (the agents examples) |
   | `geometer-verify` at the release tag | anyone checks a shop's record with `geo-verify` |
   | The `agents` repository at a tag | the panel, the `geometer` CLI, the templates and the plugin |
   | The user docs, exported to the site's /docs | how to do all of the above |

   `npx @geometer/init` stays in the repository and is not part of the builder release; whether to publish it again is
   the owner's call (D86).
8. **Docs**: `docs/user` loses the workspace pages and steps; the runbook, READMEs, support matrix and Explanation
   follow; Deferred D17 is closed as removed.

## Consequences

- 42,898 lines of text go with the two apps (and the app's icons), plus the geo-host shell, the Desktop and web release steps, two
  release scripts and the retired cases (exact counts in Explanation, "The workspace app removed").
- Builders lose nothing: their tools never used the workspace. People who used `geo open` as a browser workspace lose it;
  the commands it wrapped (`geo check`, `geo replay`, `geo verify`, `geo regression`, `geo guard`, `geo prove`,
  `geo assessment`, `geo status`) stay.
- The loopback API outlives its UI. It is tested and used by the qualification, but no person uses it; D86 says when it
  goes.
- **Requalification.** Every case whose inputs include `crates/geo-host`, `apps/cli`, `tools/release` or the case files
  is stale until the owner's next requalification, which runs on the paid runner after the requalification is trimmed.
  The new `R13-installed-restart-parity` has no evidence yet. `license_check.py` and `check_support_matrix.py` ran and
  passed outside `geo-qual`; the other edited R13 scripts and the build scripts were checked for syntax only.
- The workspace docs (`../docs`) that describe R10 as a CLI/UI/CI workflow, the Desktop app or the workspace need an
  owner edit; this repository does not edit them.

## Source and revisit

- Investigation at `4fc4bae7`: the greps and reads summarised under Context, and the `agents` repository's `bundle/`,
  `plugin/` and `examples/` (main, 9 November 2026).
- Revisit when the R13 and Linux-runner scripts move to CLI commands (then remove the loopback API and `geo open`, D86),
  or when builders need a local engine interface the panel cannot give (then build it in the panel, not here).
