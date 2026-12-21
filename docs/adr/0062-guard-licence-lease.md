# ADR-0062: Guard checks fleet's licence lease offline and enforces the gentle wind-down (B13, Guard's half)

Status: **accepted and built (8 November 2026); decisions 1 and 5 changed on 11 November 2026 by
[ADR-0070](0070-guard-requires-the-licence.md)** (the owner's decision 39): a build with a key now holds a shop with a
block to the lease (no good lease, or a lease that does not list the shop, is no licence: everything but refunds,
cancellations, reads, lists, `patch`, `delete` and a send to the owner is refused), and a build with fleet's production
keys refuses to start a shop's Guard without the block. A lease that runs out is still decision 7's wind-down. The
placeholder build restricts nothing, as below. Originally: Guard's half of plan B13 (workspace
[implementation plan](../../../docs/plans/implementation-plan.md)); fleet's half is [ADR-0059](0059-fleet-licence-lease-and-service-counts.md),
which fixes the token format byte for byte. Code: `adapters/boundaries/guard/src/licence.rs` (the verifier, fleet's rules,
what Guard holds, the watcher), `src/licence_keys.rs` and `build.rs` (the built-in keys), `licence-keys.txt` (the
placeholder), `src/config.rs` (`[licence]`, and the whole file read strictly), `src/engine.rs` (step 5a of the decision
path, the 402), `src/selfcheck.rs` (`run_licence`), `src/admin.rs` (`GET /admin/licence`), `src/reload.rs`,
`src/server.rs`, `src/transport/mod.rs`, `src/main.rs` (`verify-bundle --config`, start warnings). Tests:
`tests/licence_format.rs` (every fleet vector) and `tests/licence.rs` (Guards on real leases). The per-shop templates in
`deploy/pathways/bookings/` carry the block. Nothing is deployed, no image is built, and the agents repository was not
edited: its change is in [Deferred D83](../Deferred.md#d83--guards-licence-check-b13-what-is-left-and-the-agents-repos-change-8-november-2026).

## Context

- ADR-0059 fixed the lease (`gl1.<kid>.<payload>.<sig>`), the extension (`gx1.`), the replay rule, Guard's rule for one
  shop (`effectiveState` at `serverNow`), and that refunds owed, cancellations and existing bookings go through in every
  state (`allowsRecovery`). Its vectors (`apps/fleet/test/fixtures/licence-vectors.json`) are signed with RFC 8032's
  published TEST 1 key.
- The bundle (agents repo) already keeps the newest good lease in `state/licence/lease`, the newest issue time in
  `state/licence/seen.json`, and extensions in `state/licence/extensions/*.gx1`, and its runtime refuses new work in the
  wind-down itself. Nothing outside the runtime refused it. The bundle wrote the exact `[licence]` block it would put in
  `guard.toml` (its Deferred, "Guard does not check the lease"), and held it back because Guard's `Config` ignored
  unknown tables: the block would have done nothing while reading as if it did.
- Plan B13: Guard refuses unlicensed new work with its own reason, `subscription_suspended`, keeps enforcing every
  limit, and a licence never widens a limit. Never block money owed to a customer, delete data, or switch off without
  warning.

## Decisions

1. **`[licence]` in `guard.toml`**: `lease_file`, `seen_file`, `extensions_dir`, `deployment` (the server's id in fleet),
   `shop`, `wind_down_refuses`, `stopped_refuses`, and two settings the bundle's draft lacked: `owner_numbers` (the shop
   owner's number or numbers) and `recipient_field` (default `to`, WhatsApp's). Without them Guard could not tell the one
   send the final stop allows. Paths are relative to the file. Missing files are not an error. The configuration
   **refuses a list that names an operation that must always go through**: anything starting `refund` or `cancel`, `read`,
   `list`, `get`, `lookup` (and `<word>_...` of each), `patch`, `delete`. So no file can turn the licence against money
   owed to a customer. The block goes on the per-shop Guards (Razorpay, WhatsApp, calendar), not the model Guard, which
   serves the whole server.
2. **The whole file is read strictly.** The top-level `Config`, `[[agents]]` and `[[admins]]` refuse unknown fields and
   tables, by name, like the nested tables already did. Every `guard.toml` the monorepo ships (the five templates, the
   Compose example, both Kubernetes config maps), every one `geo guard start` writes, and every one the bundle generates
   holds only known settings (checked by hand and by `tests/licence_format.rs`); no field was ever removed from `Config`,
   so no older file has a stale one. `migrate-config` is strict too.
3. **The verifier is fleet's `checkToken` in Rust**, the same checks in the same order with the same codes: length, four
   parts, prefix, a lowercase kid among the built-in keys, exact base64url (alphabet, no length that leaves one over,
   re-encodes to itself), a 64-byte signature, Ed25519 over the ASCII of the first three parts as received
   (`ed25519-dalek`'s `verify_strict`), then the JSON, `v` 1, `kind`, and the version-1 shape read from the parsed value
   with the exact key counts (6, 9, 5), the id pattern, the enums, and whole numbers from 0 to 2^53 - 1. Two places are
   stricter than fleet's JavaScript, only for payloads fleet never signs: an id must be text (JavaScript's regex test would
   accept the number `123`), and a shop that is not an object is `wrong_shape` (fleet would throw). `newer_than`,
   `server_now`, `effective_state`, `takes_new_work` and `allows_recovery` keep fleet's signatures; Guard's extra time
   floor is added where it calls them. No new crate: `ed25519-dalek` and `base64` were in the lock through geo-verify and
   geo-contracts.
4. **The keys are built in at compile time.** `build.rs` reads the file `GEO_GUARD_LICENCE_KEYS` names (an absolute path;
   one 64-hex public key per line, as fleet's `licence key show` prints it, `#` notes allowed, anything else fails the
   build), or else the committed placeholder `licence-keys.txt`, **which holds no key**. A release build sets the
   variable to the file of fleet's production public keys. The tests that run a Guard on a lease set it to
   `tests/fixtures/licence-test-key.txt` (RFC 8032's key). No private key is part of any build, and none is committed.
   The placeholder holds no key, not the test key, so a release that forgot the variable cannot accept a lease anyone can
   sign: it verifies nothing and restricts nothing, and says so (`/admin/status` warnings, a start warning, `keys_from`).
   A build with the test key is flagged the same way.
5. **What Guard holds.** The newest good lease for its deployment, in memory. A lease file that is missing, empty,
   broken, signed by another key, for another deployment, or older than the one held (`newer_than`) changes nothing: the
   lease held stays in force until it runs out, as the bundle's contract says. Its sense of time is the later of the
   clock, `seen.json`'s `newest_issued_at`, the `issued_at` of the lease and of every good extension it read, and its own
   clock high-water mark (kept in its store across restarts). It never goes back while the process runs. A shop the
   lease does not list, and a Guard that has taken no lease, are not restricted.
6. **The state is worked out on every call** (`standing`), because a lease that runs out changes no file: fleet's rule,
   with the latest `until` of the good extensions that name this deployment or `*`.
7. **Enforcement is its own step, 5a, before the decision**, after authentication, the tenant and operation checks, the
   agent stop, unlisted routes and the kill switch. A suspended call therefore creates no hold, approval or reservation.
   - **The wind-down** refuses the operations in `wind_down_refuses`. **The final stop** refuses those and the ones in
     `stopped_refuses`, except a call whose recipient field is one of the owner's numbers. The digits are compared, with
     `+`, spaces, dashes and brackets ignored. The exception applies only to what `stopped_refuses` adds, never to a
     wind-down operation.
   - **The refusal is a 402** with `guard.code` and `guard.reason_code` both `subscription_suspended`, `sent: "no"`,
     `retry: "no"`, a reason that starts `subscription_suspended:`, and a `detail` holding the state, the shop, the
     operation, the lease serial, the time it was judged at, `stop_at` and `export_until`. Over MCP it is the tool's
     error, as every refusal is. It has no rule evaluations: it is not a policy denial.
   - **Everything the licence lets through is decided by the policy as before.** A licence never widens a limit, and no
     rule, limit, hold or kill switch is weakened or turned off.
   - **Watching (shadow), it is a would-refuse and the call is sent**, like the kill switch. Shadow's promise is that
     nothing is stopped. Switching to shadow needs the same edit of `guard.toml` as removing the block. Recorded as the
     choice; the bundle writes `enforce`.
   - **Readiness does not change.** A wound-down Guard stays ready, so refunds keep working and fleet's live minutes are
     not touched.
8. **Read again when the files change, never a restart.** Like reload.rs's rule (a bad file changes nothing) and the TLS
   watcher's pattern, a thread started with the server reads the three paths every second. It compares a SHA-256 of their
   contents, so a same-size rewrite counts, and records a state change even when no file changed. The files are read at
   start, before the first call, and again on every reload. A changed `[licence]` block is applied live by a reload; it
   starts again from the files, keeping only the time floor.
9. **A tripwire** (`selfcheck::run_licence`): for each listed operation a route reaches, the call an agent would make
   goes through `classify` and the licence's own check (the function step 5a calls), with the shop put in the wind-down
   and in the final stop. In the final stop the probe is a send to a number that is not the owner's. It must be refused.
   The tripwires run with the policy's at start, after a reload or rollout, periodically, and in
   `verify-bundle --config`. An operation no route reaches is not tested (it cannot be called). The Razorpay template's
   tripwires go from 8 to 10.
10. **Evidence and admin.** Each refusal is a `guard_decision` entry whose reason starts `subscription_suspended:`. Each
    lease taken is a `control:licence_lease_taken` entry, each file not taken a `control:licence_not_taken` entry (with
    why, never the token), and each change of the shop's standing a `control:licence_state` entry. `GET /admin/licence`,
    and `licence` in `/admin/status`, show:
    - the built-in key ids, the test key flagged, and where they came from;
    - the deployment and the shop;
    - the lease held (serial, `issued_at`, kid, when it was taken);
    - the shop's entry, its state, whether new work is taken, and what is refused now;
    - the time it was judged at, the newest issue time, the extensions' reach and count;
    - what the last read did not take, and why.

    `geo_guard.licence_refusals` counts refusals by state.

## Consequences

- With the bundle's change (D83), a builder who edits the runtime, or the runtime's `licence.json`, no longer gets new
  work through. What is left is a builder who edits `guard.toml` or the files Guard reads: deterrence by the image's
  terms, as B13 says, not DRM.
- `cargo test -p geo-guard` without the variable fails `tests/licence.rs` at once, with a message naming
  `GEO_GUARD_LICENCE_KEYS` and the fixture. Run it alone with the variable set. Setting or clearing the variable
  rebuilds geo-guard.
- **Rollout order:** a `guard.toml` with a setting a Guard does not know is now refused, not ignored. So the bundle must
  write `[licence]` only into Guards whose image is at least this one. Its pinned image is that version.
- A replay across a restart is limited by the floor, not refused. The lease held is not persisted (D83). An old lease
  played back after a restart, with seen.json and the store's clock mark intact, means the wind-down at most, because its
  cover has passed at that time.
- The release procedure gains one step: build `geo-guard` with `GEO_GUARD_LICENCE_KEYS` pointing at fleet's production
  public keys, and check `GET /admin/licence` shows that kid and `test_key: false` (D83).

## Source and evidence

`tests/licence_format.rs` (no variable needed) and `tests/licence.rs` (with the variable), run under the machine's
heavy-command limits; the counts are in the Explanation entry of 8 November 2026. Local evidence only: no gate in
`qualification/status.toml` changes. Qualification cases whose inputs changed (for the whole-tree requalification at the
end): every case whose inputs include `adapters/boundaries/guard`, `adapters`, `deploy`, `tools/release` or `Cargo.lock`
(the R15 Guard cases, R13-guard-*, R13-guard-deploy-files, the R13 Linux and installed cases, R13-licenses-notices-sbom,
the R16 cases that run Guard), plus `R0-clean-build-without-donors` and `R0-no-donor-references`.

## Reconsideration triggers

- The bundle writes the block and mounts the folder (D83): run its proof against an image built with the test key, and
  check that Guard and the runtime refuse the same calls.
- A builder needs the lease held across a restart even with the bundle's files rolled back: persist it in the store.
- A plan wants another set of operations held back (payouts, say): it is a list in the block, not a code change.
- fleet's format moves to version 2 (a new prefix): add it beside version 1 here, with its vectors.
