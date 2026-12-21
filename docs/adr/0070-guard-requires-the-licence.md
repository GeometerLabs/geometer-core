# ADR-0070: A release's Guard runs a builder's shop only under Geometer's lease; builders get a trial lease at pairing

Status: **accepted and built (11 November 2026), the owner's decision 39** (workspace
[implementation plan](../../../docs/plans/implementation-plan.md), checkpoint item 14c): "Make Guard refuse to run a
builder's shop without a lease … Builders would get a trial lease for testing." It changes two decisions of
[ADR-0062](0062-guard-licence-lease.md) (1: the block is optional; 5: a Guard that has taken no lease, and a shop the
lease does not list, are not restricted) and adds fleet's trial to [ADR-0059](0059-fleet-licence-lease-and-service-counts.md)'s
lease. The lease's format does not change. Nothing is deployed, no image is built, and no qualification case was run.

Code: Guard `adapters/boundaries/guard/src/licence_keys.rs` (`Build`, `check_mix`), `build.rs`, `src/licence.rs`
(`build`, `enforcing`, `serves_only_chat`, `block_missing`, `Standing::Unlicensed`, `refusal_unlicensed`),
`src/selfcheck.rs` (`check_bundle_for`), `src/engine.rs`, `src/reload.rs`, `src/main.rs`; tests `tests/licence.rs`,
`tests/licence_required.rs`, `tests/licence_format.rs`, `tests/harness/licence.rs`. Fleet `apps/fleet/src/trial.ts`,
`src/licence.ts` (`issueTrialLease`, `admitTrialShops`), `src/store.ts` (schema 13), `src/billing-api.ts`,
`src/cli-licence.ts`, `src/cli-billing.ts`; test `test/trial.test.ts`. Release `tools/release/build-linux.sh`
(`--guard-image-keys`), `build.sh`, `guard-image-smoke.sh` (step 3b). The agents repository's side is on its branch
`lease-required-11nov` (bundle `init`, `deploy`, the panel, the Docker proof).

## Context

- ADR-0062 built the check but left three ways to run a shop with no lease at all: a `guard.toml` with no `[licence]`
  block (nothing checked), a block with no good lease (not restricted), and a lease that does not list the shop (not
  restricted). The bundle wrote the block only when `geometer.json` pinned a key, and `init --licence-key` was optional:
  a builder who left the flag out was never paused.
- **The pinned key was not the hole.** Guard never reads `geometer.json`: `[licence]` has no key field (strict reading),
  and `refresh_licence` checks with `built_in_keys()` only. A lease signed with a builder's own key is `unknown_key` and
  never taken. The bundle's deployer checks a lease with the pinned key before keeping it, and the deploy refuses a
  running Guard whose built-in kids differ from the pinned ones. So a builder's own key could fool the open runtime,
  never Guard. The hole was "no lease means no restriction".
- The same `geo-guard` program is in the `geo` downloads (`geo guard start`, `geo mcp proxy`, the Compose and Kubernetes
  examples), where no Guard has a block. The qualification case `R15-pg-whole-suite` runs the whole Guard suite on a
  test-key build whose harness Guards have no block.
- The lease lists shops by id with exact fields (ADR-0059), and a server has no shops when it pairs.

## Decisions

1. **The keys built in decide, never a setting.** `licence_keys::build_of`: no key is the **placeholder** build (as
   before: nothing restricted, no block needed); RFC 8032's published test key alone is a **test** build; keys none of
   which is the test key are a **production** build. `build.rs` refuses the test key beside any other key. Nothing in
   `guard.toml` or the environment changes the kind in a shipped binary; a `test-hooks` build (never shipped) may be told
   `GEO_GUARD_TEST_LICENCE_BUILD=production`, so the tests can run a release's rules on the test key.
2. **A build with a key holds a shop with a block to the lease.** No good lease for the server (no lease file, an empty
   or broken one, one signed by a key not built in, one for another deployment), or a lease that does not list the shop,
   is `Standing::Unlicensed`: **no licence**. Everything is refused except what a licence never refuses (refunds,
   cancellations, reads, lists, `patch`, `delete`) and a call whose recipient field is one of the owner's numbers (the
   relay asking the shop's people about a refund Guard holds), unless the wind-down's list names the operation. It does
   not depend on the block's lists, because a block may list nothing and the Guard in front of a builder's own API has
   operations no list names. The refusal is the same 402 `subscription_suspended` shape (the runtime's
   `GuardSuspendedError` handles it), with `detail.state` `no_licence` and `detail.why`; the admin view says
   `state: "no_licence"`, `licensed: false`, `refuses_now: ["*"]`, and the build. It never becomes the final stop.
3. **A lease that has run out is ADR-0062's wind-down, unchanged.** Only the operations the block lists are refused; a
   send still goes; dates alone never make the final stop. The tripwires are unchanged (8 become 10 with the block).
4. **A missing lease never stops Guard from starting.** "No lease file" after the block is present is no licence from
   the start (decision 2), not a refusal to start: a start refusal would stop refunds owed, and a lease file can be lost
   or not yet written. A freshly installed server is never stuck: pairing writes the trial lease before the first
   deploy (decision 7), and each shop is listed by the answer to the heartbeat that first reports it. A new trial shop's
   Guards take no new work for that minute or two (a heartbeat every 60 s, the deployer's pass every 10 s while
   `apply --watch` runs, Guard's watcher every second; without the deployer running, until the next `deploy`); its
   connection checks are reads, which go through. The install starts the deployer before any shop is added; the bundle
   README's manual steps start it after the first deploy, and say so.
5. **A production build refuses to start a shop's Guard without the block.** `licence::block_missing`, called from
   `check_bundle_for` (start, rollout, rollback, `verify-bundle --config`), from `Guard::new` for the stored policy, and
   from a reload that drops the block (refused with nothing applied). Watching (shadow) is no way round it. The words
   say what is missing and how to pair: "this Guard serves a shop, and this release of Guard runs a shop only under
   Geometer's licence: guard.toml has no [licence] block … Pair the server with Geometer (the install command does it
   and writes the lease, or run `geometer init` with --licence-key), then deploy the shop again …".
6. **Only the model Guard runs without the block.** `serves_only_chat`: a policy with at least one route, every one a
   REST route named `chat`. That is a structural test, not a flag: a builder who makes a shop's Guard look like the
   model Guard must rewrite its policy to serve only `chat`, and so loses the shop's limits and the record of its
   operations. The test and placeholder builds need no block anywhere (the whole suite, the qualification run on the test
   key, and every developer's Guard keep working).
7. **Fleet issues a trial lease at pairing** (`apps/fleet/src/trial.ts`). The terms are one constant, `TRIAL_TERMS`:
   30 days, up to 3 client businesses (shops, during a trial: a shop with no plan has no business name to group it), the
   plan the lease names (`business`), and an extension at most 365 days past today. Once per account: a second server
   paired to the same account joins the same trial with the days that are left. The pairing endpoint calls
   **`billing.licence.issueTrialLease(account, server)`** (inside its own transaction is fine; it joins it): it starts
   the trial if there is none, pairs the server, and returns `{ lease, trial: { account, started_on, ends_on,
   businesses, admitted, first, ended } }`, the lease to write on the server. It throws `TrialError` in plain words for
   a partner's account, Geometer's own server, a server already on another account's trial, or the licence off. Each
   heartbeat first admits the shops it reports with no plan (`admitTrialShops`, in `afterHeartbeat`), while the trial
   has days and room; the lease lists each admitted shop `active`, `expires` and `paid_through` at the trial's end,
   `grace_days` 0, until it is given a plan (a plan wins). After the end Guard and the runtime wind it down by date. The
   heartbeat's answer says `licence.trial_ends` for such a shop (the trial's last day, since 12 November 2026), for the panel's
   "the last day of the trial is <day>". The operator moves
   an end later with `licence trial extend <builder> --until <day> [--reason]`; `licence trial start` does by hand what
   pairing does; `licence trial show` lists it. Schema 13 adds `trials` and `trial_shops` (the servers a trial covers are its account's, in pairing's
   `deployment_owners`); nothing is
   billed for a trial shop (it has no `shop_plans` row).
8. **The bundle always writes the block for shop Guards.** `init` refuses without `--licence-key`; `deploy` and
   `check` refuse a server with no key pinned, or an image that does not read the block (before, a note and no block).
   The panel shows a shop the lease does not list as "No licence yet", and a trial shop's end day. The Docker proof
   inits with the test key and writes a lease listing every shop it adds before its first deploy.
9. **The release builds two `geo-guard`s.** The downloads' is built with no key (the placeholder), so `geo guard
   start` and `geo mcp proxy` hold nobody to a lease; `build-linux.sh` and `build.sh` refuse
   `GEO_GUARD_LICENCE_KEYS` in their environment. The Guard image's is built a second time by `build-linux.sh
   --guard-image-keys <fleet's production public keys>` into `DIR/guard-image-<arch>/geo-guard`, and the image is made
   with `build-guard-image.sh --binary` from it. The smoke test's new step 3b fails an image that starts a shop's Guard
   without the block, so a placeholder or test-key image cannot pass as a release.

## Consequences

- What it stops: a release's Guard takes no new work for a shop Geometer's lease does not cover, as the bundle sets
  it up, and does not start a shop's Guard without the block. Guard cannot verify which shop a block names: a builder
  who hand-edits a shop's block to name another shop the lease covers gets round it (the bundle writes the block's
  `shop` equal to the top-level `tenant`, so a production check of that equality would raise the bar; not built). What
  it does not: the server is the builder's, and the agents repository is open. The
  runtime holds no keys, so going around Guard means rewriting the open templates to call the providers directly, or
  taking the downloads' keyless `geo-guard` into an image of one's own and editing the open bundle's checks; either
  way the shop runs without the release's Guard, its limits, its record and the papers built from them. Watching
  (shadow) refuses nothing at all, policy included, and records each would-refuse. A builder can also edit the
  block's `owner_numbers` to let sends through in no-licence and the final stop, and empty its lists so a lapsed lease
  refuses nothing (decision 3 kept the wind-down as it was); payments and new bookings stay refused in no-licence.
  Deterrence by the image's terms, as B13 and ADR-0062 say, not DRM.
- Residual of decision 3: a lapsed lease on a Guard in front of a builder's own API refuses nothing, because the
  bundle's lists name only the templates' operations (`create_link`, `insert`, `send`). Recorded in Deferred D92.
- A shop with neither a plan nor a trial slot takes no new work at its Guards. A partner's shops on Geometer's server
  need plans before the release's image runs there.
- Two jobs of 11 November add fleet migrations. On the integration branch pairing is schema 12, this one 13 (and the
  paper signers 14); a server's account is recorded once, in pairing's `deployment_owners`.
- The release takes one more `cargo build -p geo-guard` per architecture (geo-guard alone should be rebuilt; the time is not measured).

## Source and evidence

Tests written, **not run** (the owner's instruction of 11 November 2026: every branch's tests run once, together, on the
integration branch). Guard: `tests/licence.rs` and `tests/licence_format.rs` with the test key, `tests/licence_required.rs`
with the test key and `test-hooks`, and the unit tests in `src/licence.rs`. Fleet: `test/trial.test.ts`. Checked:
`cargo check -p geo-guard --features test-hooks --tests` (result in the Explanation entry of 11 November 2026) and
`node --check` on every TypeScript file touched. Not run at all: no production-keyed binary was built or run end to end
(decision 9's build and smoke step), the Docker proof, and the release scripts (`build-linux.sh --guard-image-keys` and
the smoke step 3b were written and checked with `bash -n` only). No gate in `qualification/status.toml` changes; cases
whose inputs changed: every case with `adapters/boundaries/guard`, `apps/fleet` or `tools/release` in its inputs.

## Reconsideration triggers

- The pairing endpoint lands (item 14b): it calls `issueTrialLease` and the install writes the lease into the server's
  fleet folder; then `licence trial start` is only for the operator.
- The owner changes the trial's terms: `TRIAL_TERMS` in `apps/fleet/src/trial.ts`.
- Enterprises run the Guard image for their own tools: they need a lease of their own, or an image built without keys.
- A lapsed lease should hold back an own API's new work: a list per own API in the bundle (D92).
