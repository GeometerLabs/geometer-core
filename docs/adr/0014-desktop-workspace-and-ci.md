# ADR-0014: One application-service layer for Desktop, the workspace and CI

**Superseded in part by [ADR-0065](0065-remove-workspace-app-releases-for-builders.md) (9 November 2026):** the web workspace and the Desktop shell were removed; the application-service layer (`geo_host::app`), the durable checks in detached workers, the loopback server's API and authorization (now hidden, a local API for the qualification tools) and the CI exit policy stay.

Status: accepted, 28 September 2026 (R10). Evidence cases are in
[r10.toml](../../qualification/cases/r10.toml); the gate's status and gaps are in the
[ledger](../../qualification/status.toml). Fix verification and kept regressions were
seams that reported "not available yet" until the live replay/verify work landed; see
the note at the end (29 September 2026).

## Context

R10 ([plan](../../../docs/engine/plan.md) §4) needs a free Desktop app, a shared workspace and
CI over the same host store, with no import step (architecture §14). The flow is: open a
project, run a check, see the problem, replay it, check a fix, keep the check. People
should not need Geometer's vocabulary (campaigns, trials, witnesses, reductions) to do it.

Before R10, `geo open` was a read-only loopback page over explore reports. It had no
authentication (architecture §15 says loopback alone is not enough), no way to start
work, and nothing shared with a desktop shell.

Constraints that shaped the design:

- `explore::explore`, `workload::run` and `explore::replay` have no cancel hook, and
  other streams own their internals.
- `Home::open` ran crash recovery unconditionally. It removed partial writes and marked
  every running campaign interrupted, so a second process on the same home damaged the
  first process's live work. That covers `geo ci` next to the Desktop, a CLI command, or
  a restarted server.
- macOS WKWebView has no WebDriver, so native window interaction cannot be automated.

## Decision

1. **One layer, `geo_host::app`.** Everything a surface does goes through it:
   - projects: grants of canonical folders, re-validated on every use;
   - read-only readiness, with the automatic plan and one grouped request;
   - checks, problems, rules and review, history, terminals;
   - `geo ci`.

   It calls the existing host functions and builds `ExploreOptions` in one helper. The
   CLI, the workspace server, the Desktop shell and `geo ci` are thin adapters over it.
2. **Checks are durable records run by detached workers.**
   - A check is written to the store before anything runs.
   - A worker process runs it: `geo app worker <id>`, or the Desktop binary with
     `--geo-worker <id>`. The worker has its own process group, so it outlives the
     server or window that started it, and Stop can signal everything it started.
   - A worker that disappears is detected by its pid. Its check becomes `interrupted`,
     the campaigns it started become interrupted, their unfinished trials become
     invalid, and ownership GC removes its containers.
   - `geo ci` and tests run checks in-process (`Launcher::Thread`).
3. **Shared home, safe recovery.** `Home::open` takes a shared lock on `<home>/lock`
   for the process lifetime. It runs crash recovery only when an exclusive try-lock
   succeeds, which means no other process is live. This changes a file outside R10's
   ownership; the change is small and accepted.
4. **Authenticated loopback server** (axum):
   - binds 127.0.0.1 only;
   - requires `Host` to be `127.0.0.1:<port>` or `localhost:<port>` (DNS rebinding);
   - accepts a per-launch secret in two forms:
     - an HttpOnly, SameSite=Strict cookie, obtained by exchanging a one-time, 10-minute
       sign-in code. The code leaves the address bar by redirect, and the secret never
       appears in a URL;
     - a bearer token in a 0600 file `<home>/app/servers/<pid>.json`, for local tools;
   - requires the server's own `Origin` on every write and on the terminal WebSocket.
     Bearer calls with no Origin are accepted, since a cross-site page can set neither;
   - accepts JSON bodies only;
   - sends a strict CSP.
5. **Web workspace** (React + Vite, `apps/web`):
   - `build.rs` embeds it in `geo-host`, so `geo open` and the Desktop serve it with no
     network. Fonts are bundled, with their OFL notices.
   - The Desktop (Tauri 2, `apps/desktop`) runs the same server in-process and opens the
     sign-in link in its window.
   - The page is a remote origin to Tauri and has no IPC. The native folder picker is
     reached through the server's authenticated API and runs in Rust.
6. **Plain language is computed on the host** (`app::story`, `app::readiness`):
   - the consequence ("Order o-1 was refunded twice for the same refund request rr-1");
   - numbered events per tool, with the model's consultations as context, because their
     relative order is not recorded;
   - evidence, limits and replay status.

   Technical identifiers stay in Details.
7. **CI policy.** Exit codes, first match wins:

   | Code | Meaning |
   | --- | --- |
   | 1 | Confirmed failure: a declared or CI-enabled rule broke, or a test failed |
   | 3 | Infrastructure failure |
   | 2 | Missing required evidence: an approved rule was `unknown`, results were incomplete, nothing could be checked, or the run was stopped |
   | 0 | Candidate findings only, or no problems within the stated limits |

   Approved rules that no run exercised are reported. They gate only with
   `--require-exercised`; otherwise a fixed project whose tasks never send mail would
   fail forever because of its mail rule. `not_applicable` never counts as missing
   evidence.
8. **Rule review has two steps.** "Use this rule" records intent review for the rule's
   exact digest; the workspace then treats that rule's problems as confirmed. "Also
   check it in CI" enables CI for the digest; only then does `geo ci` fail on it. Both
   steps go through `rules::review`.
9. **Tauri's `freezePrototype` is off in the Desktop shell.** It froze the page's
   built-in prototypes and stopped the workspace's JavaScript from running (found by
   the smoke test: the page loaded but made no API calls). The page is a remote origin
   with no IPC, and its server sends a strict CSP. The window may only navigate within
   the workspace's origin.
10. **Closing the Desktop window quits the app and stops its server.** Running checks
   continue and are recoverable. Terminal sessions stay running, as `geo shell` detach
   does, until stopped from the Terminal page.

## Consequences

- Every surface shares one lifecycle.
  - A problem found by `geo ci` appears in the workspace.
  - A review made in the workspace changes what `geo ci` enforces, and survives a
    restart.
  - Stopping a server or window does not lose work.
- Stop is honest, but its effect depends on the step. A running explore, workload or
  replay is abandoned: its worker is killed and ownership GC cleans up. `run_tests`
  receives the cancel flag.
- A check's plain-language stage comes from host log lines (`outcome::humanize_log`). A
  changed log format degrades the stage text only; the record and the log are
  unaffected.
- Workers are the running binary: `geo`, or the Desktop executable. A moved or replaced
  binary during a check is not handled.
- The early workspace's read-only routes (`/api/campaigns`, …) remain, behind the same
  authentication.

## Reconsider when

- the host gains cancellation for explore, workloads or replay (then use it instead of
  killing the worker);
- remote workers or multiple users need the API (the per-launch secret and loopback
  binding are single-user by design);
- a native WebView automation path appears for macOS, or Linux/Windows shells are
  qualified.

## Note, 29 September 2026: the seams are wired

The live replay/verify host functions (R9, [ADR-0016](0016-live-minimization-replay-and-fix-verification.md))
landed, and the two seams now call them: `app::verify_fix` runs `replay::verify` on the
project as it is now and `app::keep_regression` runs `replay::keep_regression_with`,
both as background checks. `geo ci` also runs the project's kept regressions
(`replay::run_regressions`) under the same exit policy. The decision above is unchanged:
the surfaces call host functions and re-implement none of them. What changed is that a
problem whose run cannot be repeated live is refused up front in words instead of
"not available yet". The `NotAvailableYet` type and availability constants are removed.
