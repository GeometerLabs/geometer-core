# ADR-0034: Keep the images Geometer pulls between checks, until `geo gc` or low disk

Status: accepted, 13 October 2026 (owner's decision during a hands-on review). Implemented in
`crates/geo-env/src/images.rs` (`keep_after_run`, `release_after_run`), called at the end of a run by
`crates/geo-env/src/runtime.rs` (environment teardown), `crates/geo-host/src/sandbox.rs` (sandbox removal) and
`crates/geo-host/src/session.rs` (terminal sessions). Replaces the "removed after use" half of the image rule in
AGENTS.md for pulled images.

## Context

Every image Geometer pulls is recorded in the pull ledger, and until now it was removed as soon as the run that pulled
it ended. On a Go project that meant downloading `golang:1.27-bookworm` (about 800 MB) for every check: 3 minutes of a
3 minute 23 second check were spent preparing the sandbox, and nothing in the product said why. The owner wants checks
that a non-engineer can run and follow; a fixed three-minute wait on every check works against that. The rule existed
because this machine's disk was nearly full (about 17 GB free at the time); it now has about 76 GB free.

## Decision

1. **Pulled images stay after a run** while the disk holding the host home has at least `GEO_IMAGE_FLOOR_BYTES` free
   (default 15 GiB, the free space the README already asks for). Below the floor, or when free space cannot be
   measured, they are removed at the end of the run as before.
2. **They stay in the ledger**, so `geo gc` still removes every image Geometer pulled, and images the person had
   before are still never recorded or removed.
3. **Images Geometer builds** (agents, generated apps, the gateway) are still removed after each run.
4. `GEO_KEEP_IMAGES=0` restores removal after every run (for CI machines with small disks).

## Consequences

- A second check of the same project skips the download: setup takes seconds instead of minutes.
- Disk use grows with the number of different toolchains checked, bounded by the floor; `geo gc` reclaims it.
- The floor is measured on the host's disk. On macOS, Docker's images live in its virtual machine's disk, which can
  fill up separately; that case still ends in Docker's own "no space left" error.
- Qualification tools that check for leftovers already run `geo gc` first and are unaffected.

## Reconsider when

- A check fails because Docker's own disk filled up with kept images (then also measure Docker's disk, for example
  with `docker system df`, against the floor).
- People run Geometer on machines where 15 GiB free is not normal (then lower the default or add a size cap).
