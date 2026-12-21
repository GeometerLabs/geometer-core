# ADR-0069: Remove the local API and the host features nothing reaches; keeping a check needs a person at a terminal

Status: **accepted (9 November 2026), owner's decision 34.** It finishes what [ADR-0065](0065-remove-workspace-app-releases-for-builders.md)
left on purpose (the hidden local API and `geo open`, Deferred D86 items 1 and 2) and takes the three release-process
decisions of the same list. No qualification case was run for this change, and no gate's status was edited: the cases
it touches are stale and need the paid requalification ([ADR-0066](0066-tight-release-gate-for-builders.md)). What is
left open is in [Deferred](../Deferred.md) D86 and D90.

Note, 11 November 2026: the owner answered the open questions of D90. Autonomy levels 2 to 5 are retired (the map reads
level 0 or 1 and Guard's own sentence), `geo mcp try keep --yes` is dropped (it asks the same question as
`geo regression keep`), the grant-file refusal stays, and the six on-demand cases stay on demand. Guard's approvals,
spend limits and exceptions are unchanged. Details are in D90.

The owner, 9 November 2026, on the six questions D86 left: the agents repository runs no CI of its own (a builder copies
`examples/ci/geometer.yml`); geometer-verify keeps its CI; `@geometer/init` stays on npm and in the monorepo as a package
for teams and companies (plan B58) and is published when it changes; Guard's image tag follows the release number; the
host features nothing reaches are removed before the paid requalification; keeping a check needs a person at a terminal.
This record covers the monorepo's side of the last four.

## Context

After ADR-0065 the loopback JSON API (`geo_host::open`, 1,747 lines with two route files, run by the hidden `geo open`) had no
person using it. Four kinds of code still depended on it: the R13 release scripts (through `relbase.Server`), seven
geo-host test files, `geo mcp`'s `check_fix` (one function), and a set of host features that only its routes reached.
Builders have other ways to everything those features did: limits in the agents panel, going live through the plugin's
link, WhatsApp approvals through Guard, the shop's record and its export, crash tests before every update.

`geo regression keep` used to keep a check on one command. `geo mcp`'s `keep_check` already names the command for the
person to run instead of running it; an assistant with a shell could still run the command itself.

## Decision

1. **Remove `geo_host::open`** with `open/assessment_routes.rs` and `open/trust_routes.rs`, the hidden `geo open`, the
   `server` test and the block of `live_r4` that read the store through the API. `axum` and `tokio` leave geo-host's
   dependencies.
2. **Remove the host features only the API reached:**
   - granting an autonomy level or a ceiling, the expiry and step-down machinery, the grant-derived Guard
     configuration and the review queue (`authority.rs`, 1,856 lines; Guard's hooks into it in `guard.rs`);
   - launch boards, waivers and typed confirmations (`launch.rs`, and from `conditions.rs` the confirmations, waivers,
     the board templates and the `backtest`, `real_provider` and `person_confirmed` conditions);
   - the activity view, the containers view, the automatic recheck (`auto_recheck.rs` and the `trigger` field of a check);
   - the comparison view (`compare.rs`), certificate-link routes (the routes only), Guard's backtest, approving a held call up
     to an amount, denying with a reason, the approval card's context and history (`guard/approval_context.rs`,
     `guard/control.rs`), the dated audit export, and the stage labels of the readiness inspection.
   Guard itself (`adapters/boundaries/guard`) is untouched, and so are `geo guard`'s commands. Guard's backtest is rebuilt for
   shops as plan item B63, reading the shop's record. One addition: a grant could add approvals and spend caps to a tool's bundle
   from files under `<home>/guard/<project>/authority/`, which nothing reads now, so `geo guard setup --answer watch`, `promote
   --confirm-production` and `bundle` refuse while such a file exists instead of building a bundle with less in it (D90 item 7).
3. **Kept, although the brief listed them, because a command a person runs reaches them:**
   - `geo app worker`: `geo prove incident-check` and `incident-keep` start check workers through it;
   - `certlink.rs` and its tests: `geo certificate publish` and `unpublish` use it (only the routes went);
   - `trust.rs`, the condition checks and `LEVEL_NAMES`: `geo status` reads them. Its level now comes from what Guard
     is doing (a stopped Guard reads as level 0, a watching one as level 1 and not enforced), and with `backtest` and
     `person_confirmed` gone the defaults for levels 4 and 5 ask for fewer conditions;
   - `readiness::inspect` and its stage callback: `geo ci` prints its progress from it. Only the `STAGES` labels went.
4. **The qualification scripts drive `geo` through its commands.** `relbase.Server` is replaced by `relbase.Host`:
   `geo app start` (a detached worker, so a script can watch it from other processes and stop it), `geo app show`,
   `geo app stop` and `geo app snapshot` (hidden, a few dozen lines over the same `app::` functions the routes called),
   `geo guard` for the Guard flow, `geo regression list`, `geo replay`, and `geo ci --json` for the previous candidate.
   `restart_parity.py` can no longer restart a host, so it checks that a check outlives the process that started it and that
   separate `geo` processes read the same records. `start_problem_check` moved into `app` for `check_fix`.
5. **Keeping a check needs a person at a terminal.** `geo regression keep` shows the problem, the rule it broke and where
   the check is written, names any outcome `--allow` would allow, and asks yes or no. It refuses when stdin is not a terminal.
   **There is no `--yes` flag and no environment variable around it**, because either would hand an assistant's shell
   the bypass this exists to remove. `geo prove incident-keep`, which also keeps a check, asks the same. Tests call
   `geo_host::replay::keep_regression_with` directly, test the command through a real pseudo-terminal for the question
   and without one for the refusal.
6. **Release process.** `@geometer/init` is published when it changes (runbook 9.6). Guard's image tag is the release
   number, `geo-guard:<V>`; the `pathways-preview.N` tags and the floating `:pathways-preview` stay in the registry for
   templates that still pin them, and nothing moves the floating tag any more. The release tooling takes the tag as an
   argument (`build-guard-image.sh --version`, `ghcr_index.py --version --tag`), so only the runbook and the example in
   `ghcr_index.py` changed.

## Cases

No case was retired: each kept something a person still reaches.

| Case | What changed |
| --- | --- |
| R10-app-services | `--test server` dropped (the API's authorization tests are retired with the API); a practice-project and fault-refusal test (ported from the API's routes) added to `tests/app.rs` |
| R10-assessment-host | the workspace-routes test became a library test that checks a report from its text with the key the person chose |
| R18-local-model-setup | the four model-setting tests that went through the API call `app::model` directly; `open.rs` left its inputs |
| R18-setting-store-and-cli | `open.rs` left its inputs |
| R13-two-installed-candidates | runs `geo ci --json` for both candidates and reads the store's SQLite for what a person sees |
| R13-recovery | `geo app start`, `show`, `stop`, `snapshot` |
| R13-installed-restart-parity | retitled "record parity": no host to restart, so a detached check outliving its starter and identical reads across processes |
| R13-installed-guard-prove | the Guard flow through `geo guard` commands |
| R13-linux-runner-refund (not in the gate) | `geo app start`, `geo replay`, `geo regression keep` on a pseudo-terminal |
| R13-linux-image-ci (not in the gate) | unchanged: it runs `ci --json` only |
| R10-signin-link-guard | already merged into R10-app-services (ADR-0066); its test is among the retired ones |

Up to 22 unit tests in `authority`, `compare` and the removed parts of `trust`, `conditions` and `guard` left with the code; the
test files `authority.rs` and `compare.rs` were in no case. The R4 live test lost its read through the API.

## Consequences

- **Not run.** The Python scripts were checked for syntax only. `R13-two-installed-candidates`, `R13-recovery`,
  `R13-installed-restart-parity`, `R13-installed-guard-prove` and every case whose inputs include `crates/geo-host`,
  `apps/cli` or `tools/release` are stale. `geo-qual check` reports it; the paid requalification is the next step.
- **An assistant that can fake a terminal** (for example with `script`) can still answer the question. The question
  removes the accident, not the determined bypass (Deferred D90).
- **Size.** Numbers are in Explanation, with the commit they were counted at.
- **Reconsider** when a builder-facing way to keep a check from a panel exists (the plugin's confirmation link), or when the
  levels of `geo status` are given another source.
