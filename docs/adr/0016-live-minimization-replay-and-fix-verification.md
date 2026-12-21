# ADR-0016: Live minimization, portable replay and fix verification

Status: accepted, 28 September 2026, for the host wiring in
[replay.rs](../../crates/geo-host/src/replay.rs) and its live cases in
[r9.toml](../../qualification/cases/r9.toml). It completes the live half ADR-0012 left
proposed, except fresh model sampling (Q56's live half), which stays proposed. Gate
status is in [status.toml](../../qualification/status.toml).

## Context

ADR-0012 put shrinking, portable replay and fix verification in a pure crate behind a
`Runner`. ADR-0013 made exploration live: tool calls are held at controlled gateways
and `live::run_forced` runs one trial from a verified reset with a forced schedule.
Four problems remained for live findings:

- **Nondeterminism.** The shrinker trusted each run. A live run can lose a violation
  (timing, a stall) or gain one, so a single run can accept a wrong candidate or refute
  a right one.
- **Pins.** The R4 recipe pinned only the revision. A second worker needs everything
  else a replay depends on, including what it cannot see: the image a tag resolved
  to, the tool doubles' contracts and seeds, the gateway build, declarations kept
  outside the project. None of these may default to a match.
- **Neighbourhoods.** `verify` counted neighbourhood trials the caller supplied.
  Nothing chose them.
- **Correct rejections.** Default requirements keep an accepted node accepted. A fix
  that refuses a duplicate with 409 is correct but reads as an unexercised path.

## Decision

- **A scenario is a workload recipe.** Each task of a live scenario becomes a process
  node with op `<service>:<run template>`. Its input is an identity slot holding the
  task's input text verbatim, so a replay sends the recorded bytes and the model tape
  still matches. `LiveRunner` implements `Runner` over `run_forced`, and alternative
  ids keep the `<actor>/...` form, so `Runner::node_of` works unchanged. Workload
  recipes run through `WorkloadRunner` in their wave order. They have no schedule
  control, so a forced id there is a divergence.
- **Flake policy in the core, confirmation in the host.** `shrink::Config::confirm`
  runs the original and every executed candidate n times, and the verdicts must agree.
  A disagreement refuses the candidate as `unknown` with a `flaky:` detail, so it is
  never accepted and no minimality claim rests on it. After shrinking, the host
  replays the accepted witness again from fresh resets. If one replay is refused, the
  result is reported as flaky, not accepted, and the finding keeps its original
  witness. The ShrinkReport is stored with the finding. `one_minimal` is stated only
  when the core established it with confirmed runs, and the basis says which kinds of
  step were tried.
- **Pins from the running plan.** The recipe pins these values:
  - the revision, as the snapshot digest without kept regressions;
  - the environment plan, as a projection of services, builds, commands, environment
    and secret references, independent of the checkout path;
  - the scenario and its fault setting.
  Dependencies are pinned one by one:
  - external declarations (without `regressions/`);
  - each tool and model binding;
  - the pulled images by id: the resolver, backing services and Dockerfile bases.
    Built application images derive from the revision and are not pinned;
  - the gateway binary, which carries the doubles and the stand-in;
  - Geometer's `Cargo.lock` and `toolchains.lock`.
  The model pin names the stand-in, the gateway build as its revision, and the tape
  digest. A replay whose worker reports anything different is incompatible.
- **A clean worker shares only the machine.** `export_bundle` writes the portable
  record, the tape, a copy of the project's snapshot files and a copy of external
  declarations. `worker_replay` then works from that bundle alone:
  - it opens a fresh home, with its own store, vault and pull ledger;
  - it checks the copy's revision and provisions fresh containers from it;
  - it re-derives the rules and finds the target by digest;
  - it replays with the recorded tape and no model upstream.
  The Docker daemon and build cache are the same host's, and the report says so.
- **The neighbourhood is chosen by the host.** `geo_search::Explorer::seeded` is an
  exhaustive DFS seeded with the replay's executed path, so its first trials are the
  nearest neighbours. It takes this narrow entry point rather than a hand-built
  frontier, whose prefix digests are private to geo-search. The number required is
  fixed when the regression is kept: the alternatives the recorded witness left
  untaken, capped at 4.
- **Explicit allowed outcomes.** `verify::allow` adds an outcome to one node's
  requirement as a decision stored in the regression, which changes its id and
  digest. An unknown outcome can never be allowed. The rule must still be evaluated
  and hold, and the node must still run.
- **Regressions are immutable and reviewable.** A regression's id derives from its
  content. It is kept in the store and as a JSON file under `.geometer/regressions/`,
  or under `regressions/` of an external declarations directory. The file carries the
  canonical record, its digest (checked on load) and the tape. Both locations are
  outside the revision and declarations pins, so keeping a regression never makes its
  own finding incompatible.

## Consequences

- Live shrinking costs at least twice as many runs (plus the confirming replays).
  Budgets count every run. The default is 60, with 3 rounds, 2 confirmations and 2
  final replays.
- Task inputs and actors' commands are not simplified. Only nodes (tasks) and forced
  decisions shrink live. Value and input passes act on workload recipes.
- A pulled image whose tag moved between recording and replay makes the replay
  incompatible. This is the intended reading, but it can surprise.
- Fix verification uses the scripted stand-in fresh (same version) for the replay and
  the neighbourhood, so tool results that differ from the recording do not become
  tape divergences. Exact replay with the tape is the clean worker's job.
- Model upgrades still have no live experiment: no fresh call to a different model is
  made by any host flow (Deferred D19).

## Reconsider when

- A remote or second physical worker exists (R14): the bundle is the unit it would
  receive.
- A live adapter controls a boundary other than HTTP tool calls, so decisions can
  have other shapes.
- Nondeterminism measured on live fixtures makes two confirmations too few, or too
  many.
