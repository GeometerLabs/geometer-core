# Deferred implementation work

Updated: 28 September 2026. This records local limitations and when to address them;
it is not a second system plan or gate-status ledger. The
[workspace plan](../../docs/engine/plan.md) owns sequencing and the
[qualification ledger](../qualification/status.toml) owns status and qualification
gaps. Required R4 amendments below are pending work, not permission to defer them
past their acceptance gate.

## D01 — Trust-layer contract amendments

**Owner/gate:** contracts + rules, R4a/R4c. **Type:** code/design.

The existing trial-based schema, protocol fencing and row-oriented R4 additions do
not yet represent production context, delegated authority or external action intent.
Keep the foundation; add versioned identities, tool/model records, general rule
bindings and secret/redaction provenance before building further agent features.

**Progress (R4):** geo/2 `ExecutionContext` with geo/1 migration in three languages,
`PrincipalContext`, `ToolContract`/intent/attempt/receipt identities with shared intent
vectors, `RuleVersion` digests with per-mode `RuleBinding`, `Approval`, `Activation`,
`Finding`/`ReplayRecipe`, tool/model bindings and plan secret references are implemented
with R4 cases; gateway payloads and recorded prompts are redacted. Remaining: a
`ModelInvocation` record (model calls are observations plus tape entries today),
`GuardDecision` records (guard decisions are observer observations), `EvidenceEnvelope`,
and redaction of shell transcripts and command lines. Principals are not yet
authenticated at the gateway (agents send no identity the tool world verifies).

**Trigger:** the next R4 batch, before extending/accepting generated schemas.
**Close with:** cross-language compatibility vectors and Q46–Q49/Q67–Q68 from the
[qualification requirements](../../docs/engine/qualification.md). See
[the source-linked amendment audit](../../docs/engine/plan.md#6-what-must-change-in-r0r3).

## D02 — Safe agent endpoint policy and complete tool reset

**Owner/gate:** host + environments, R4. **Type:** code.

Shell discovery deliberately permits open network. Current reset covers declared
services and recreated processes, not arbitrary provider effects, callbacks or model
memory. Controlled agent testing requires explicit endpoint policy, secret references,
stateful tool doubles and independently observed effect ledgers.

**Progress (R4):** `EndpointPolicy` is recorded on every sandbox session (open
discovery is `live_discovery` and never a safe test; unverified egress probes say so)
and derived for the tool world, where tool/model hostnames are gateway aliases on an
internal network (live: IP literals and undeclared hosts are blocked and reported).
Stateful payments/email doubles with ledgers, idempotency, approvals and MCP exist;
their ledgers, approvals and the model cursor are reset participants, and a skipped
ledger blocks the next trial. Not built: callbacks/outboxes, provider test accounts,
https/pinned-TLS interception, a per-host egress proxy and observed agent memory.

**Trigger:** before advertising safe agent task execution or recorded replay.
**Close with:** bypass attempts, credential-leak controls, two tool tenants/instances,
unknown provider effects and contaminated callbacks/memory; Q49–Q54. Production
credential custody and reconciliation remain R15 obligations.

## D03 — Environment readiness, setup and topology gaps

**Owner/gate:** environments + discovery, R4 for the chosen cohort; R11 otherwise.
**Type:** code/qualification.

R3 records a three-second still-running readiness fallback, Prisma-only migration
and seed discovery, flattened Compose networks, unapplied service resource limits
and opaque services without state projections. MySQL and WireMock recipes exist
without live qualification. A pulled image that another Geometer home still uses
remains in the first home's pull ledger until a later `geo gc`; automatic cleanup
when the last other home exits is not implemented. These are limitations, not
supported-feature claims.

**Trigger:** qualify semantic readiness and the HTTP tool environment during R4;
add other setup/service paths when selected for a supported cohort.
**Close with:** actual startup and useful workflow, negative readiness/setup cases,
reset/recovery evidence and accurate topology/limit reporting. Do not silently alter
an application's networking contract to make a case pass. Cross-home image cleanup
needs a concurrent-use and crash-recovery case before claiming automatic last-user
removal.

## D04 — Platform, runtime and adapter breadth

**Owner/gate:** platform + adapters, R4/R6 for real adapter protocol; R11/R13 for breadth.
**Type:** code/infra/qualification.

Recorded execution uses macOS arm64 and Docker Desktop. Open-source runtime paths,
other host/worker combinations, stronger isolation and some runner/runtime cells
remain unqualified. Discovery/execution adapters are currently in-process Rust;
the target executable protocol has not qualified all attachment paths.

**Trigger:** actual adapter isolation/native-runtime need, or expansion of the release
matrix. Qualify an open-source local runtime path before claiming that release property.
**Close with:** real framing/backpressure/process-failure cases and installed lifecycle,
reset/cleanup and hook/routing tests for each claimed combination. See Q40–Q45.

## D05 — Reference semantics, codec and storage breadth

**Owner/gate:** core + contracts, R4/R6/R7/R11/R13 as applicable. **Type:** code/qualification.

The R1 ledger leaves JVM/Go codecs, locks/blocking/message/timer reference semantics
and filesystem/power-loss coverage open. Do not generalize three-language codecs,
finite models or APFS process-abort tests to untested behavior.

**Trigger:** before a dependent adapter/search feature or platform claim is admitted.
**Close with:** compatible vectors, independent finite-model parity and actual
storage/recovery tests appropriate to the additional claimed scope.

## D06 — Independent corpus and portable recovery

**Owner/gate:** qualification + platform, R0 gaps and R4/R12 extensions.
**Type:** review/infra.

Some corpus labels still require independent review, agent cohorts need enrollment,
reference-machine targets need additional measurements, and donor recovery archives
live outside the repository. A standalone clone cannot verify an absent archive.

**Progress (R4):** an agent corpus is enrolled
([agents.toml](../qualification/corpus/agents.toml)): three development repositories read
in place with external declarations, two held-out repositories pinned only, rejected
candidates recorded. Onboarding findings are in D13. Labels are still pending review.

**Trigger:** R4 corpus enrollment, R12 independent evaluation, or changes to recovery
and distribution. **Close with:** independently justified labels, pinned access/source,
complete onboarding denominators and actual recovery/measurement evidence. Preserve
current ledger gaps until evidence changes them.

## D07 — Production enforcement and anchored evidence

**Owner/gate:** runtime + evidence, R15/R16. **Type:** planned implementation.

The current host, protocol guard and artifact store are not production Guard or
Prove. Atomic reservations, exact-call approvals, provider reconciliation, bypass
qualification, signed checkpoints and independent export verification need their
own implementations. The workspace architecture defines these system requirements.

**Progress:** Guard (R15, D23) and Prove (R16, D24) now exist as local, `live_owned`
implementations. What is still open is in those entries; this one closes with them.

**Trigger:** stable R4 identities/rule/evidence contracts and the Guard/Prove sequence
in the workspace plan. **Close with:** Q57–Q71 obligations relevant to each module,
independent runtime/evidence tests and R13 release qualification. An existing artifact
hash or duplicate-command rejection cannot close this work.

## D08 — Desktop and broader agent integration

**Owner/gate:** host + UI + adapters, early R4 integration then R10/R11.
**Type:** planned implementation (the Desktop half is now R10 work, see D17).

**Progress (R10):** the Tauri Desktop shell, the shared web workspace and `geo ci` run
over one host API and store ([ADR-0014](adr/0014-desktop-workspace-and-ci.md),
Explanation §14). Guard and Prove were shown as not available then (both have screens now: Explanation §20, §21). What remains of the
Desktop part is listed in [D17](#d17--desktop-workspace-and-ci-limits); broader
framework/provider support stays here.

**Trigger:** deeper agent framework/provider adapters (R11). **Close with:** qualified
adapter combinations beyond the R4 fixtures; keep unqualified Guard/Prove actions
unavailable.

## D09 — In-progress R4 gateway evidence

**Owner/gate:** adapters + rules, R4b. **Type:** code + live evidence. **Status:** closed
by `R4-gateway-live`.

The Q10 test passes after the TxnEnd naming fix. The loss test never saw loss because
the host collector folded `gateway.loss` into a health counter without keeping the
observation, and a zero-capacity rendezvous buffer rarely overflows. The collector now
keeps loss as evidence, and a deterministic `fault-drop-observations` fault uses the
real loss path (buffer overflow itself is unit-tested). Remaining limitation: fault
cuts only on simple/sync (`Q`/`S`) messages (recorded in the R4 ledger gaps).

## D10 — Workload breadth and schedule control

**Owner/gate:** workloads + search, R5 then R6/R11. **Type:** planned implementation.

R5 imports workloads from schemas, routes, tasks, conversations and sessions and runs
them without controlling timing. Limits:
- Contention is sought with bounded repeats (no chosen interleavings); only applications
  that carry node ids to their store (`/*geo:action=*/`) get attributable contention.
- Route analysis reads source text for five server styles; anything else (dynamic
  routes, other frameworks, bodies built indirectly) is a named gap. GraphQL, gRPC,
  browsers, queues as entry points and library APIs have no importer.
- Only bearer/API-key/cookie test credentials are presented; login flows (OAuth2
  authorization code, sessions with CSRF) are gaps. An application that runs outside the
  planned environment (no Compose service builds it) has its routes imported, not run.
- Process nodes run one at a time; two agents cannot contend with each other yet.
- Existing test targets are imported as nodes but run through `geo run` (R2), not the
  workload executor. Promoted sessions replay commands only (no environment services);
  environment variables and directory changes are carried by running them in one shell.
- Supplied conversations are answered by the scripted stand-in; varied inputs reuse the
  supplied turns with substituted values, not fresh model behaviour.

**Trigger:** R6 schedule control and adapter protocol freeze; new target cohorts (R11).
**Close with:** chosen interleavings replacing repeats, protocol-level carriers, and
importer/credential cells qualified per cohort.

## D11 — Search core limits before live exploration

**Owner/gate:** search + adapters, R6. **Type:** planned implementation.

The [search core](../crates/geo-search/src/lib.rs) is pure and qualified against finite
models and model adapters ([ADR-0008](adr/0008-controlled-exploration-core.md)).

Live wiring, the two agent languages contending, mixed services, live Q17 and the Go
probe are now covered by the R6 live cases ([ADR-0013](adr/0013-live-exploration-through-controlled-gateways.md)).
Live limits are in D16.

Remaining limits of the core:
- **Locks.** The reference model has no locks. R7 added blocking receives, message
  redelivery, virtual-time timers and data choices (see D14).
  - Source-set DPOR explores an actor's several alternatives together.
  - It still degrades to full exploration when another actor's step disables an
    alternative (a receive losing its message, a cancelled or earlier timer, a shared
    fault budget). Lock-aware races are not implemented.
- **Coarse dependence.** Predicates are opaque: any write in the namespace may match.
  Range bounds are inclusive, and unorderable values overlap. This is correct but coarse,
  so fewer alternatives are pruned.
- **Monitors.** Order-sensitive monitors are declared by hand, not derived from
  `RuleVersion` families. Live searches run without monitors, which is sound only for
  order-insensitive rules such as at-most-once. The report says no monitor is derived.
- **Conformance evidence.**
  - Conformance runs an exhaustive search within a budget, which is costly live: each
    trial is a verified reset.
  - Its `Evidence` names an adapter string, not an `AdapterManifest` version digest.
    The live adapter binds the gateway version and a digest of the actors and tool
    bindings into that string.
  - A consistent footprint lie still passes.
- **Stalls and resume.**
  - Stalls, rejected evidence and divergent replays halt the search; resume retries.
    There is no retry or nondeterminism policy for flaky live adapters.
  - No preemption bounding or coverage-guided budget allocation (A18).
  - The host does not persist frontiers.
- **Interface.** One Go probe has passed conformance; no JVM probe exists. The adapter
  interface for boundaries other than HTTP tools is not frozen.

**Trigger:** admitting locks, Postgres or broker boundaries as decisions; freezing the
adapter interface; flaky live adapters.

**Close with:**
- reference parity extended to locks and messages, with lock-aware races;
- conformance evidence bound to adapter manifests and cross-checked against an
  independent observer;
- monitors derived from rule families;
- persisted frontiers resumed after a host restart.

## D12 — Deterministic rule pipeline limits

**Owner/gate:** rules + host, R8 (R8a done without live evidence; R8b open).
**Type:** planned implementation + evidence.

R8a proposes candidates from SQL files, OpenAPI 3 request bodies, tool-contract templates
and line-level test assertions ([ADR-0009](adr/0009-deterministic-rule-pipeline.md)).
Limits:
- SQL is a handwritten subset: CREATE TABLE/TYPE ... AS ENUM/UNIQUE INDEX, ALTER TABLE
  ADD/DROP CONSTRAINT and COLUMN, SET/DROP NOT NULL, DROP TABLE, INSERT ... VALUES seeds.
  Partial and expression indexes, exclusion constraints, CHECKs beyond one column against
  literals (with `col = v`/`col IS NULL` exemptions), `NULLS NOT DISTINCT`, domains,
  triggers and ORM schema files (Prisma, Django, SQLAlchemy models) are rejections, notes
  or unread. Unnamed constraints cannot be dropped by a later migration (a note says so);
  RENAME and ALTER COLUMN TYPE are noted, not applied. Only the Postgres recipe is marked
  as enforcing its constraints; other engines' constraints are labelled unenforced.
- SQL files are attributed to a store only when the plan copies them into a service, or
  when exactly one SQL store exists. Each store is one namespace per service: a table in
  two databases of one service is ambiguous for the observer (R4 ledger gap).
- API bodies bind to tables and columns by name; responses, query parameters, nested
  objects and `allOf`/`oneOf` are not read. Test assertions are read one line at a time
  (Python `assert`, `expect`, Node `assert`); variables, helpers and loops are not followed.
- Argument allowlists and approval thresholds are not proposed (no contract declares
  them); authority scopes and MCP input schemas are not read.
- Schema candidates run live in `geo explore`, `geo replay` and `geo workload run`, all of
  which read observer state around each trial (live test `live_state.rs` on
  qualification/applications/r8/desk-state: a state candidate found on one interleaving,
  the same candidate in a workload run, and CI-enabled gating after review). That is one
  Postgres fixture with a value-domain candidate, not a measured yield.
- No observed-regularity mining, no metamorphic or differential relations (Q27's
  metamorphic half), no ranking of supplied candidates (Jev-style) and no held-out,
  repository-split evaluation with independent labels (R8 exit). Model proposals (Q26's
  model half) exist since R8b, with a smoke measurement on owned, implementer-labelled
  ports only; their limits are in [D18](#d18--recording-double-domain-agents-and-model-proposals).

**Trigger:** independent repositories with migrations or ORM schemas (R11/R12); a
frozen, independently labelled held-out set (R12).
**Close with:** a frozen held-out evaluation of precision and incremental yield against the
deterministic baseline (the live state path itself is now exercised, see above).

## D13 — Independent agent onboarding gaps

**Owner/gate:** discovery + tool world + explore, R4/R5, then R11/R12. **Type:** code +
review.

Running the enrolled agent corpus unchanged (see
[agent_corpus_run.py](../tools/agent_corpus_run.py)) showed:
- **Discovery.** Endpoints configured in files an agent reads (tiny-agents `agent.json`)
  are invisible to static discovery, which reads service configuration and source only.
  The OpenAI Agents SDK (`openai-agents`, `from agents import`) and
  `@huggingface/inference` are not known model clients: the Stripe email-support agent is
  not found and no gap says so. A library-constant endpoint (the toolkit's
  `https://mcp.stripe.com`) yields neither an endpoint nor a TLS gap. A monorepo root
  build context is scanned under the 400-file bound, so what is found depends on walk
  order. Both tiny-agents are found as agents, but from incidental evidence (the TS one
  from `ai` in `packages/inference/package.json`, a provider's URL string and a snippet
  fixture; the Python one from `openai` text in the inference client), not from the
  agent's own model call: right answer, wrong reasons.
  A tool endpoint configured by host name rather than URL (Probot's `GHE_HOST` for
  ChatGPT-CodeReview) is not attributed to the agent, so its GitHub calls get no
  lost-reply trials; pr-agent's URL-valued `GITHUB.BASE_URL` is attributed and does.
  *Resolved in part by [D21](#d21--zero-configuration-onboarding-limits): host-name settings
  and URLs in image-baked configuration are now endpoints; a library-constant https endpoint
  is reported as unresolved.*
- **Explore search.** Lost-reply trials are planned only for tools static discovery
  attributes to the agent. Both tiny-agents are found as agents without tool endpoints,
  so they get baseline trials only; parity reports the model and tool reached anyway.
  Proposal: also plan one lost-reply trial per effectful operation reached in the
  baseline. A task whose agent service is not planned runs as a vacuous trial (every rule
  unexercised) instead of being refused.
- **Tool world.** Resolved in part: the recording HTTP double (D18) answers declared
  route sets, and two domain agents run live against it as a simulated GitHub REST API
  (ChatGPT-CodeReview, pr-agent). Still out of reach: TLS endpoints (D02), SMTP/IMAP, and
  tool clients built without a base-URL setting (villesau/ai-codereviewer, cirolini/
  genai-code-review, the Stripe toolkit's constant MCP URL: recorded as failed onboardings
  in the manifest).
- **Model stand-in.** Chat completions only: Responses-API agents (the OpenAI Agents SDK
  default) cannot be driven. Scripts match the first user turn as a plain string, so
  content-part arrays or context placed in the user turn do not match. The tiny-agents
  CLI is not driven (on a closed stdin the Python CLI loops on empty input); the corpus
  uses their documented `Agent` API instead.
- **Environment.** The base-image scan reads Dockerfile heredoc bodies as instructions
  (a heredoc line starting with `from` is taken as a base image); corpus Dockerfiles avoid
  it. `dockerfile_inline` is unsupported (needs a contract field).
- **Setup effort (recorded interventions).** Per development entry: a Compose model and
  a Dockerfile (none ship one usable unchanged); an `agent.json` and a ~25-line driver for
  the documented `Agent` API baked into the image; huggingface.js is built as its CI
  builds it (root workspace install first; installing only the build tools fails because
  a package build type-checks spec files that import vitest); for huggingface_hub
  `HF_HUB_OFFLINE` cannot be set (it also blocks the configured model endpoint).
  Domain agents: ChatGPT-CodeReview is built from its TypeScript source with its own build
  script and driven by a ~20-line webhook-delivery driver; pr-agent needs the uv version its
  lockfile names, tiktoken encodings fetched at image build (the trial network has no
  egress) and `CONFIG.PUBLISH_OUTPUT_PROGRESS=false`; both need a hand-written GitHub
  fixture set for the fields they read. An Express settings read in a bundled dependency
  (`app.get('trust proxy fn')`) made the route importer panic (fixed).
- Held-out declarations are written at frozen evaluation and counted as setup effort.

**Trigger:** the next R4/R5 batch touching discovery, explore search or doubles; R12
evaluation. **Close with:** lost-reply trials on every live independent agent (discovery
attributing host-name-configured tools, or trials planned from the baseline's reached
operations), discovery finding the enrolled agents from their own model calls or naming
why not, and a payments or ticketing domain agent exercised live. (A domain agent over
http is now exercised live: `R4-agent-corpus-domain-explore`.)

## D14 — Fault, timer and model-alternative limits before live injection

**Owner/gate:** search + adapters + rules, R7 (then R15 for live Guard coordination).
**Type:** planned implementation + evidence.

R7's core offers faults, timer expiries and recorded values as alternatives and is
qualified only against finite models ([ADR-0011](adr/0011-faults-and-alternatives-as-decisions.md)).
Deliberate limits:
- **Live alternatives.** The controlled tool gateway offers the lost reply of an effectful
  call (`timeout_after_effect`, ADR-0013), and (ADR-0028) the lost request, the partial
  effect of a multi-part call and a lost acknowledgment; the live adapter offers virtual
  timers of the recording double (ADR-0017) and crash/restart of an actor. All five R7 exit cases
  are live in both agent languages with handled variants and controls; the repeated message,
  expired approval, stale worker and refund/shipment cases were closed by
  [D20](#d20--live-fault-and-timer-limits-r7-exit).
  - The other gateway faults (truncated stream, dropped observations, drop after commit)
    remain host-armed one-shots.
  - No broker, process-crash or clock control exists on the R5 store or agents.
  - What remains not live (duplicate delivery, visibility timeouts, crashes inside a call,
    partitions, latency, skew) is [D31](#d31--remaining-live-fault-class-limits).
- Reference semantics are deliberately small: faults are bounded per actor (one in the
  tests); redelivery happens only through a lost ack or a crash of the holder (no
  visibility timeout, nack/requeue policy or dead-lettering) and requeues at the front;
  a crash restarts the program at once (no supervisor delay, no crash that stays down);
  no network partitions, latency, clock skew, lease renewal or provider errors that fail
  after a partial effect other than the modelled partial call.
- Timer operations share one clock key, so reductions prune little among them, and
  timers or receives that disable alternatives degrade source-set DPOR.
- Q54 is covered only for an unrecorded request (excluded, never answered live).
  Truncated or cancelled model streams and changed tool schemas are R4 tape checks, not
  R7 alternatives. Tapes hold one response per request digest; several recorded
  responses per request (the recorded-alternatives mode of Q56) and fresh sampling with
  cost budgets and persisted responses are not built; `sampled` is only a label.
- Hostile content is exercised in a finite agent model with coded arguments. The tool
  world has no retrieval or tool-output injection, and there is no hostile/benign
  content corpus.
- Logical effect counts rely on a stable provider effect id; receipts without one are
  separate effects. `Approval` still carries no expiry. `EffectReceipt` gained optional
  `readings` (ADR-0017): the recording double records, at dispatch, the virtual clock and
  whether the cited approval or lease was valid, and `effect_requires_reading` decides from
  them. Readings are provider-side facts on one virtual clock; clock ids and comparison
  across clocks are not built (D20).
- The Guard replay (which violating paths a per-call rule stops before dispatch, which
  need provider coordination) is a test, not a report surface.

**Trigger:** wiring R6/R7 to the R5 environment and agents; a gateway tape with several
responses per request; Guard shadow work (R15).
**Close with:**
- broker redelivery and process crash controls with reset;
- recorded-alternative tapes replayed through the gateway;
- a hostile-content corpus with benign quoted controls, judged by rules.

## D15 — Replay, minimization and fix verification before live wiring

**Owner/gate:** replay + host, R9. **Type:** planned implementation + evidence.
**Status:** closed by the host wiring in
[replay.rs](../crates/geo-host/src/replay.rs) ([ADR-0016](adr/0016-live-minimization-replay-and-fix-verification.md),
cases `R9-live-lost-ack`, `R9-live-contention-shrink`, `R9-host-pins`,
`R9-shrink-flake-policy`, `R9-allowed-rejection`, `R9-seeded-neighbourhood`).

These items are now done:
- a host `Runner` for live scenarios and workload recipes;
- `geo shrink` with a confirming replay and a flake policy;
- PortableReplay with a dependency map computed from the plan;
- replay on a clean worker (fresh home and containers on the same host);
- `geo verify` with a host-chosen neighbourhood;
- explicit allowed outcomes for correct rejections;
- kept regressions in the store and the repository.

What remains is in D19: a second machine, the live half of model upgrades,
incidents, and the parts of shrinking that stay model-only.

## D16 — Live exploration limits

**Owner/gate:** gateway + host (live adapter), R6/R7 (then R11 for breadth).
**Type:** planned implementation + evidence.

Live exploration ([ADR-0013](adr/0013-live-exploration-through-controlled-gateways.md),
[live.rs](../crates/geo-host/src/live.rs)) holds HTTP tool calls at controlled gateways.
Deliberate limits:
- **Boundaries.** Only HTTP tool calls are decision points: REST routes and MCP
  `tools/call`.
  - Postgres statements, broker messages, timers of the application, processes and model
    calls run uncontrolled between decisions. A worker's database work is observed at best.
    (Virtual timers of the recording double are offered by the host, not the gateway:
    [D20](#d20--live-fault-and-timer-limits-r7-exit).)
  - HTTPS, HTTP/2 and stdio MCP are not observed at all (R4 gaps).
- **Actors.** Calls are attributed to actors by the caller's container address.
  - That means one actor per service. Two tasks in one container, or workload HTTP
    nodes sharing the driver container, cannot be told apart and are refused.
  - An unmapped caller is offered as `peer-<address>` with unknown causality.
- **Footprints.**
  - Entity keys are declared per operation in `tools.toml` (`entity_key`), one key shape
    per tool, and travel as `FOOTPRINT` routes rather than a `ToolContract` field.
  - Without a declaration the scope is unknown and the operation counts as an effect.
  - Settled accesses are the declared footprint, downgraded to reads when the provider
    made no effect. They are not an independent observation, and no automatic
    cross-check against the provider ledger or observer state exists.
- **Quiescence.**
  - An actor is quiescent when held or exited. Background work that is neither (a
    long-running consumer) stalls the trial.
  - So does a caller that waits indefinitely on a dropped reply (an MCP client without
    a request timeout): after the lost-reply alternative it never returns, and the
    search halts.
  - Stalls and hold-limit breaches halt the search, with no retry policy. The hold limit
    trusts the declared `TOOL_TIMEOUT_MS`; an undeclared client timeout is assumed to be
    at least 30 s and reported as such.
- **Cost.** Each trial pays for a verified reset: seconds with the fixtures' SIGTERM-aware
  idle command, much longer for services with slow stops or recreation.
  - Live conformance repeats the exhaustive search before a reduction.
  - Sleep sets have been run live on the exit scenarios' neighbours and, with source-set DPOR, over one scenario of
    each new fault class (Explanation section 28); the R7 exit scenarios themselves were searched exhaustively.
- **Findings and replay.**
  - Findings store their schedule in the host store (`finding-schedules`), not in a
    contract record. `ReplayRecipe.faults` names the live fault as `fault-drop-response`
    (or the class's own decision name, ADR-0028) plus the alternative.
  - Replay forces the schedule on the same revision. Shrinking, `PortableReplay` and fix
    verification are R9 (D15).
- **Source/runtime parity.** Parity is attributed only from single-actor scenarios.

**Trigger:** a second boundary kind as a decision point; multi-actor containers or
workload nodes as actors; tool contracts gaining entity keys; flaky live adapters;
replay moving to `PortableReplay`.

**Close with:**
- live_owned cases where Postgres or a broker offers decisions, with footprints
  cross-checked against the observer;
- actors attributed by a carrier (header or connection metadata) rather than by address;
- a stall retry policy with its report;
- source-set DPOR live, with parity against exhaustive search on the same scenarios.

## D17 — Desktop, workspace and CI limits

**Status:** closed (9 November 2026, owner's decision,
[ADR-0065](adr/0065-remove-workspace-app-releases-for-builders.md)): the web workspace and the Desktop app were
removed, so the Desktop, terminal, accessibility, onboarding and loopback-security items below no longer have a
product to apply to. The host and `geo ci` items that still hold (a kept check across a real fix shown live,
cancellation inside explore, progress from log lines, event order) moved to [D86](#d86--the-workspace-app-removed-what-stays-and-what-is-left-9-november-2026)
item 7. The text below is the record.

**Owner/gate:** host app layer + apps/web + apps/desktop, R10 (then R13 for the
installed release).
**Type:** planned implementation + evidence.

R10 ships one application-service layer (`geo_host::app`), the authenticated loopback
workspace, the Tauri shell and `geo ci`
([ADR-0014](adr/0014-desktop-workspace-and-ci.md)). Still open:

- **Fix verification and kept checks.** Wired to the live host (D19 holds the limits of
  the verification itself). Still open here:
  - the end-to-end evidence changes no code: "Check my fix" is shown reproducing on the
    unchanged project, and a kept check passing in `geo ci` after a real fix is not yet
    shown live in the workspace;
  - "Check my fix" always uses the project folder as it is now (`replay::verify` can
    take another path; the workspace does not offer it);
  - findings recorded before live search have no schedule, so they cannot be checked or
    kept (the workspace says so and offers Check this project again);
  - if running the kept checks fails for infrastructure reasons, `geo ci` reports the
    whole set as one infrastructure failure rather than per check;
  - Check my fix and Keep this check cannot be cancelled mid-step (Stop kills the
    worker).
- **Stopping.** Explore, workload and replay steps cannot be cancelled inside the host.
  Stop kills the worker process group and ownership GC removes its containers. The
  interrupted campaign and trials are recorded, but a partially built image may be
  rebuilt next time. Only `run_tests` observes the cancel flag.
- **Progress** is derived from host log lines (`app::outcome::humanize_log`). There is
  no typed progress stream from explore, so counters are runs started and problems seen,
  never a percentage.
- **Event order.**
  - Live-search findings carry the schedule Geometer imposed on held tool calls, so
    their numbered calls are in true order and attributed to actors.
  - Findings without a schedule (the earlier fixed search, workloads) are ordered per
    tool only.
  - Model calls are never in the schedule, so they appear as a context line.
- **Terminal.**
  - The terminal is `docker attach` on a PTY into the `geo shell` session. The session
    network is open (as in R2), so it is not a safe-test boundary.
  - Escape sequences are rendered by xterm.js. Links are not auto-opened.
  - There is no per-command process tree view.
- **Desktop.**
  - macOS arm64 only, unsigned (no notarization).
  - The WebView cannot be driven by WebDriver on macOS, so native window interaction
    (clicks, the folder picker, keyboard in WKWebView) is not tested automatically. The
    smoke test proves only that the WebView signed in and used the API.
  - Closing the window leaves checks and terminals running by design; there is no
    "quit and stop everything" choice yet.
- **Accessibility.**
  - axe-core runs under jsdom (no contrast) and Playwright covers keyboard-operable
    flows in Chromium.
  - VoiceOver, zoom/reflow at 320 px, and a manual contrast review of both themes have
    not been done. No WCAG conformance is claimed.
- **Onboarding.** No external developer has used an installed build without coaching.
  The self-serve onboarding exit (plan R10, workbench workflow §15) is not evidenced.
- **Security.**
  - The per-launch secret protects against other local pages and DNS rebinding. It does
    not protect against other processes of the same user, which can read the 0600 token
    file.
  - No TLS on loopback.
  - The server is single-user.

**Trigger:** an installed release (R13); external
onboarding trials (R12).

**Close with:**
- a kept regression failing and then passing in `geo ci` across a real fix, recorded
  live;
- cancellation inside explore;
- a signed build with an install test;
- recorded onboarding sessions;
- a VoiceOver and contrast review recorded as evidence.

## D18 — Recording double, domain agents and model proposals

**Owner/gate:** tool world + corpus (R4/R5, then R11/R12); rules + models (R8b).
**Type:** planned implementation + evidence.

The recording HTTP double, the domain agents on it and R8b model proposals are described
in [Explanation §15](Explanation.md#15-recording-tool-double-domain-agents-and-model-proposals)
and [ADR-0015](adr/0015-recording-double-and-model-proposals.md). Limits:
- **Double fidelity.** Only what is declared: collection create/update/delete/list/get,
  fixture responses by concrete path, integer or prefixed sequence ids and declared
  default fields. No pagination (`Link` headers), no content negotiation (a diff media
  type needs its own fixture path), no server timestamps, authentication checks, rate
  limits, server-sent events or webhooks back to the agent. A declared idempotency-key
  lifetime is not enforced (no clocks); keys last until reset. Tenancy is one double per
  binding (its own account and ledger), not partitions inside one double. Fixtures are
  hand-written for the fields each agent reads; they are simulated GitHub, not GitHub.
- **Domain agents.** Two live (ChatGPT-CodeReview, TS; pr-agent, Python) in one domain
  (code review on a GitHub REST subset). The model is the scripted stand-in: both agents
  post its fixed text, so their effect paths (lookups, dedupe, posting) are exercised, not
  model behaviour. The redelivered-event and repeated-question controls violate declared
  at-most-once rules; whether that is a defect is for independent review. The
  ChatGPT-CodeReview Action gets baseline trials only (see D13, discovery).
- **Model proposals.** One bounded call per `geo rules propose --model`; proposals are
  limited to the state families and `at_most_once_effect` (no row invariants, transitions,
  conservation or per-call rules); no ranking of supplied candidates and no mining.
  Prompt-token budgets are estimated (characters / 4) before the call; the server's
  counts are recorded after. A persisted answer is keyed by the request digest (prompt,
  seed): changing the model without rerunning keeps replaying the recorded model's
  answer, which the record names. Only local Ollama and the scripted stand-in exist; a
  remote endpoint needs `--allow-remote-endpoint`, and no hosted provider backend exists.
- **Measurement.** Six small ports of the SDK's seeded examples with implementer-written
  labels (one development, five evaluation fixtures), three seeds, one model
  (`qwen3:8b`): a smoke test, not generality evidence; see the R8 ledger gaps for the
  numbers of the latest run.

**Trigger:** a domain agent needing pagination, SSE or callbacks; a payments or ticketing
domain agent with a configurable plain-HTTP base URL; R12 frozen evaluation.
**Close with:** a live payments or ticketing domain agent on the recording double with a
lost-reply trial; a held-out repository split with independent labels measuring model
proposals against the deterministic baseline (precision, incremental yield, cost) at a
declared budget.

## D19 — Live replay, minimization and fix verification limits

**Owner/gate:** replay + host, R9 (R14 for remote workers, R16 for incidents).
**Type:** planned implementation + evidence.

Live R9 ([ADR-0016](adr/0016-live-minimization-replay-and-fix-verification.md),
[replay.rs](../crates/geo-host/src/replay.rs)) runs on the live world with these
limits:
- **Second worker.** The clean worker is a fresh Geometer home with fresh containers,
  built from a copy of the project on the same host. The Docker daemon, its image store
  and build cache are shared. No second machine or remote lease has replayed a bundle
  (R14).
- **Model upgrades (Q56 live half).** Resolved in part: [D32](#d32--live-model-upgrade-limits) and
  [Explanation section 29](Explanation.md#29-live-model-upgrade-checks-q56). The host flow makes budgeted fresh calls
  to a local model host-side and runs changed branches live; what it does not do is listed there.
- **What shrinks live.** Tasks (nodes) and forced decisions shrink live. Task inputs are
  identity slots, and actors' commands, principals, entity identities, fault classes and
  values inside JSON inputs are not simplified.
  - Decisions are released, not reordered.
  - Workload recipes shrink through `WorkloadRunner` with the value and input passes.
    But `geo workload run` stores no Finding records, so no R5 workload finding exists
    to shrink, and none was shrunk live.
- **Nondeterminism.** The flake policy is fixed: two agreeing runs per candidate and two
  confirming replays. Nondeterminism beyond that is not measured. A one-minimal claim
  holds for the kinds of step tried, with two runs each. It is not a global minimum.
- **Fix verification.**
  - The replay and neighbourhood use the scripted stand-in fresh (same version), not
    the recorded tape. Exact tape replay is the clean worker's.
  - The neighbourhood is at most four trials plus two spare: bounded, not exhaustive.
  - Binding validation checks that services still exist. It cannot tell that a command
    moved inside a container.
  - The removed-endpoint and disabled-rule cases are evidenced on finite models. Live,
    the deleted call, the unchanged checkout and the real fix are shown.
- **Pins.** A moved image tag makes a replay incompatible (intended). Built application
  images are not pinned: they derive from the revision and the pinned base images. The
  gateway binary stands in for every adapter build, and the stand-in's "version" is
  that binary's digest.
- **Allowed outcomes** are a decision recorded in the regression. No review workflow
  exists for them beyond the reviewable file.
- **Incidents (Q63).** Only missing inputs and credential refusal are covered. Import is
  R16.

**Trigger:** a remote worker (R14); findings from `geo workload run`; flakiness measured
on new fixtures.

**Close with:**
- a bundle replayed on a second machine;
- a workload finding stored, shrunk with value passes and verified;
- a flake-rate measurement that justifies the confirmation counts.

## D20 — Live fault and timer limits (R7 exit)

**Owner/gate:** gateway double + host (live adapter) + rules, R7 (then R15 for Guard
coordination and R11 for breadth).
**Type:** planned implementation + evidence.

The repeated message, expired approval, stale worker and refund/shipment exit cases are live
([Explanation §17](Explanation.md#17-live-faults-and-timers-r7-exit),
[ADR-0017](adr/0017-live-faults-timers-and-exit-scenarios.md)). What they do not do:
- **Fault classes.** The lost reply, the virtual timer, and (since [ADR-0028](adr/0028-remaining-live-fault-classes.md),
  Explanation section 28) the lost request, the partial effect, ack loss, consumer-side redelivery and crash/restart are
  live. What is still not: [D31](#d31--remaining-live-fault-class-limits) (duplicate delivery, visibility timeouts,
  partitions, latency, skew).
- **Timers.**
  - **Per double and per tool.**
    - Virtual clocks are per double. Only the earliest deadline per tool is offered, and two
      doubles' clocks are unrelated, so "the approval expires before the lease" is not
      ordered by time.
    - Timers are dependent with their whole tool namespace and have unknown causality, so
      reductions prune little among them. Only exhaustive search ran live for the exit
      cases, at their bounds (all three or 26 or 21 schedules finished).
  - **Wall clocks.** A wall-clock timer inside an application service (or a database) is
    still uncontrolled: the scenarios' `timers = false` controls are about what the adapter
    controls, and the double itself never expires anything on wall time. No fake-clock
    injection into a service exists.
  - **Time as a value.** Timers are expiries of provider resources; a call that reads the
    current time (`now()` in an agent) sees wall time and is not explored.
  - **Idempotency-key lifetime** is still not enforced by the recording double (keys last
    until reset), so "the key expired" is not an alternative.
- **Evidence.**
  - **Readings.** A reading is the provider's own account at dispatch (a double's ledger,
    proven by its receipt lookup), not an observation of a real provider; clock readings
    exist on one virtual clock and are not compared across clocks.
  - **Fencing.** It is an opt-in argument (`enforce_if`) of the double; a real provider's
    fencing semantics (token ordering, monotonic tokens) are not modelled beyond equality
    with the current holder.
  - **Claim.** It is a provider-side compare-and-set on one field; no multi-resource
    transaction.
  - **Stories.** The workspace's plain-words story and `geo ci` name the rule, the
    effects and the readings' consequence through the rule's sentence, but a timer
    expiry in a finding's schedule is not narrated as an event ("the approval
    expired"); it appears in the schedule and the trial label only.
- **Search bounds.** Each scenario is small (two workers, two or three calls each).
  - The counts (6 and 4, 21 and 2, 3 and 1, 26 and 4 schedules) are complete only within
    the depth-8 bound and the trial budgets of the tests (24 by default, 64 for the stale
    worker).
  - Larger fixtures (more workers, more leases, retries in the workers) will need the
    reductions running live (D16) and the budgets reported as bounded.
- **Rules.** The two families read receipts of one tool (exclusive effects across tools, or
  readings from an observer's state, are not expressed). The engine donor's invariant
  library was not ported.

**Trigger:** a real broker (visibility timeout, redelivery) as a decision point (D31); a second time source (two doubles or an injectable
service clock); source-set DPOR live (D16); the Guard (R15) enforcing fencing before dispatch.
**Close with:**
- timers from two clocks ordered by virtual time, and a fake-clock control for an
  application service, with an uncontrolled control that reports the wall clock;
- reductions live over these fixtures with parity against the exhaustive search.

## D21 — Zero-configuration onboarding limits

**Owner/gate:** discovery (`geo-infer`) + host + recording double + web screen; R10 (self-serve
onboarding) and R12 (setup interventions), with R2/R4/R5 amendments. **Type:** planned
implementation + measurement.

Inference from code, descriptions and one baseline trial replaces hand-written declarations
([Explanation §18](Explanation.md#18-zero-configuration-onboarding),
[ADR-0018](adr/0018-zero-configuration-onboarding.md)). The parity results and what they missed are
in the ledger gaps; the limits behind them:

- **Tasks are commands.** An agent is run as a finite command in its container. HTTP-service
  agents (a chat endpoint), long-running servers (Probot's `probot run`) and interactive CLIs are
  not tasks, except that an agent written with the OpenAI Agents SDK or Mastra and no Dockerfile at all is run once
  through a generated driver (Explanation §18, 1 October 2026; other frameworks - LangGraph, CrewAI, the AI SDK's own agent
  loop, Vercel/LlamaIndex agents - are not recognised, and a framework agent that does have a Dockerfile keeps the Dockerfile's
  start command as before); a service repository (ticket-booking-system) is exercised by its tests and API
  (`geo ci`), not by `geo explore`, which now says so before starting anything.
- **What a task does is a guess.** Inputs are the tour ("use each tool once"), a pull request the
  provider's description makes up, or a question the README shows. The "same request twice" variant
  is generic: it finds agents that repeat an effect on redelivery, and it can also flag a repeat
  the business considers legitimate (a message sent twice). Legitimate-repeat controls (two
  different requests), handled variants (`IDEMPOTENCY=1`) and multi-actor scenarios (the r6 desk:
  an agent and a queue worker acting on the *same* refund request) are business knowledge
  inference does not have; they stay declarations or answers.
- **MCP.** Nothing in a project usually lists an MCP server's tools. They come from annotations in
  repository manifests and source, from tool calls a baseline trial observes, from the tool list of a declared
  server that runs offline (started inside the sandbox, never on the host: resolved in part by
  [D28](#d28--zero-configuration-fidelity-limits)), or from the one question. An agent that discovers its
  tools *from* a server the project does not ship (tiny-agents' default `npx` servers, a remote URL) offers the
  model nothing to tour until the tools are named: that server is refused (needs network or credentials),
  reported, and the question stays.
- **Provider descriptions.** One is vendored (GitHub REST, MIT). Others (Stripe, Slack, ...) need
  the same trimming plus a form-encoded body in the double (Stripe) and, for most, TLS: an agent
  whose client hard-codes `https://api.stripe.com` or an Octokit default cannot be redirected and is
  reported, not simulated (R11 cell). Webhook payloads are synthesised from a description's schema
  (required properties) and made coherent with the fixtures; only GitHub events exist.
- **Source scan is textual.** It sees a path literal next to a setting that names the endpoint and
  takes the method from the nearest client call (assumed when not on the same line); dynamically
  built paths, wrapper clients and generated SDK calls are missed until a baseline trial observes them.
  The trial runs one task once: operations only later tasks or a real model's choices reach stay
  unobserved, and tour arguments are synthetic (an agent that validates them may stop early).
- **Keys.** Intent keys use the argument names a description or an observed call shows; an optional
  field absent from a call makes that call's intent unknown, and a nonce or timestamp in a body
  would make every call distinct (a duplicate then goes unseen). The footprint key is one shape per
  tool.
- **Environment.** Synthesized only for a Dockerfile at the root or a node Action with a committed
  bundle; composite, Docker and Python Actions, multi-service applications, databases an agent
  needs, dependencies that must be installed at build (network at build time is the host's default
  Docker build), and settings nested in framework configuration (`GITHUB.BASE_URL` via Dynaconf)
  are not. A project with a Compose file keeps its own environment, unchanged, even when it points
  at https.
- **In-process tools of framework agents (1 Oct 2026; resolved in part 17 Oct 2026 by [D45](#d45--in-process-tool-observation-limits-adr-0042):
  the tools are observed and controlled through the frameworks' hooks, and an effect is confirmed only where it reaches a
  service the tool world answers).** The two held-out agents now onboard and run to completion
  (Explanation §18), but their tools (`@function_tool`, Mastra `createTool`) are functions in the agent's process over local
  SQLite or memory, so the run is observed at the model boundary only: no operation, effect, rule candidate or finding exists
  and the explore report's coverage is `model.chat` alone. Revisit trigger: an agent whose tools call an outside service (then
  the existing endpoint discovery applies), or a decision to observe in-process tool calls (a driver-side hook recording
  `tool_calls` the stand-in issued and their results as tool-boundary events); acceptance: a framework agent whose tool performs a
  committed effect shows it in the ledger with a rule candidate. Also open: guardrails are cleared in the driver (the stand-in's
  boolean fill is `false`); the SDK context is duck-typed from annotations; only OpenAI-shaped models are answered; workflows with
  human approval and webhook-driven flows are not run; prompts come from the README or the project's own evaluation cases, else
  the tool tour (`assumed`).
- **R12 development findings (30 Sep 2026, Explanation §25 addendum).** Still open after the fixes: a Poetry application
  pinned years ago (fastapi-realworld) needs a compiler for asyncpg on a slim image, and Geometer installs none; nx's
  `test` target exits 1 with no per-test report for node-express (only the exit status is imported); a Dockerfile that
  fails to build has an alternative environment only when the project is a node Action with a committed bundle (no
  Python or container Action, no other fallback); the port of a service is the image's `ENV PORT`/`EXPOSE`, not a value
  a Compose file overrides.
- **Confidence is a label, not a probability.** `certain`/`likely`/`assumed` are set by the source,
  not calibrated. The comparison with declarations is per route template and per host.
- **Interventions.** Questions shown and answers given are counted per project in the home; R12
  must define the denominator (per revision, per person) and count setup that is not a question
  (an image or environment the user had to provide).
- **Housekeeping.** Generated directories accumulate under `<home>/onboarding` (`geo gc` does not
  prune them yet); kept regressions do not follow a project to a new revision's directory. The
  Playwright suite's question flow was updated but not run in this pass (screens are covered by
  the component suite).

**Trigger:** R12 (measured interventions and misses), R11 (TLS cells), a second vendored provider,
a project whose tools an MCP server lists only at run time.
**Close with:**
- a model-assisted (local, labelled) proposer for tasks and tool schemas measured against these misses;
- in-sandbox execution of a project's own MCP server to list tools (done for stdio servers that run offline,
  D28; a server started by a script or Compose service is not);
- multi-actor scenarios inferred from services sharing a tool, with the shared request identity
  asked once;
- a service-agent task kind (HTTP requests to the agent's own API);
- Compose/Dockerfile synthesis for composite and Python actions and framework-nested settings.

## D22 — Release and operations limits

**Owner/gate:** release tooling + host (store, home, doctor, retention), R13 (then R15/R16 for
Guard and Prove modules, which run this gate again when they ship).
**Type:** planned implementation + evidence.

Installed candidates, versioned adapter bundles, store migration and rollback, recovery,
retention and licenses are implemented and exercised on macOS arm64
([Explanation §19](Explanation.md#19-release-and-operations-r13),
[ADR-0019](adr/0019-release-operations-and-recovery.md)). What is not done:
- **Signing and notarization.** They need a paid Apple Developer account, which the owner has
  not approved. The .app is ad-hoc signed (needed to run on Apple silicon) and the .dmg is
  unsigned, so a downloaded copy would be blocked by Gatekeeper until signed and notarized. A
  local unsigned build is not release signing or distribution evidence. The bundle manifest
  detects damage and mismatched pieces; without signatures it cannot detect a deliberate
  replacement of both the program and the bundle.
- **Other platforms.** Only macOS arm64 was built and installed. Intel macOS, Linux and
  Windows hosts, and any worker platform other than Docker Desktop's Linux VM on arm64, are
  unclaimed. The embedded gateway is built for the host's own architecture only.
- **Open-source runtime.** The only exercised container runtime is Docker Desktop, whose
  license terms are not open source (and not free for large organizations). The clause of the
  local-runtime requirement (Q45) that asks for licensed open-source dependencies is not met;
  Colima, Podman and Docker Engine were not exercised. Images are pulled from public
  registries on first use; there is no offline installation cache, so an offline first run
  fails with Docker's own error.
- **Auto-update.** There is no update channel, no update check and no signature verification
  in the installer. Upgrading is running the newer installer; the installer keeps the previous
  candidate for `--rollback`.
- **Upgrade and rollback scope.**
  - Only one step (store format 1 to 2) is exercised across real installed candidates. The
    migration framework applies several steps in order, but longer chains are not tested
    across candidates.
  - A rollback goes back one candidate, to the newest backup. Records made by the newer
    candidate are set aside, not merged back, and a second rollback in a row is refused (the
    backup is used). Only the newest backup protects evidence from retention.
  - The home layout has a version but no layout change has been migrated yet.
- **Recovery limits.**
  - *Full disk.* Tested on a 300 MB HFS+ disk image with the gate and with an out-of-space
    failure mid-check. Other file systems and a full disk while an upgrade copy is being
    made are covered by a unit test only. The Docker VM's own disk filling up is reported by
    Docker's error text ("no space left") as the same plain outcome but was not provoked.
  - *Stale workers and cancellation.* Stop still cannot cancel explore, workload or replay
    steps inside the host; the worker's process group is ended and ownership cleanup removes
    what it owned (D17). A machine that lost power mid-write relies on SQLite's and the
    store's crash recovery (R1), not re-tested here.
  - *Corruption.* Every stored object is re-hashed by `geo doctor` and at open; there is no
    background scrubber, no repair from a second copy and no protection of the SQLite file
    itself (a damaged database is reported by SQLite and is not repaired; the pre-upgrade
    backup is the only earlier copy). Evidence inside kept-check files in a project is not
    covered.
  - *Dependency mismatch.* Docker's minimum version (24) is a stated floor, not a measured
    one: only Docker 29 was run. A mismatch between the gateway image architecture and a
    different worker platform is not detected.
- **Retention.** The defaults (20 checks per project, one hour, two backups, 30 days) are not
  tuned on real usage. A dry run does not count evidence that clearing campaigns would free.
  Retention cannot tell an important old check from an unimportant one beyond findings and
  kept checks.
- **Licenses and SBOM.** The allow-list is policy chosen for this pass and has not had legal
  review. The SBOMs list packages, not files; container images pulled at run time and Docker
  itself are outside them. The Desktop's own npm tree (only the Tauri CLI, a build tool) is
  not in the notices.
- **Distribution.** No installer package (.pkg), no Homebrew formula, no checksum
  publication beyond the tarball's `.sha256`, no crash reporting, and no telemetry (none is
  wanted without approval).
- **Guard and Prove.** The candidate now ships `geo-guard` and `geo-verify` and the installed flows were run
  ([D27](#d27--shipping-guard-and-prove-limits)). A production Guard still needs the availability, fail-policy,
  fencing and policy-rollout tests of the plan; Prove needs independent export verification.

**Trigger:** an Apple Developer account approved; a second platform or an open-source runtime
claimed; a first external user installing a candidate (R12); Guard or Prove shipping.
**Close with:** a signed and notarized candidate installed from a downloaded .dmg on a machine
that never built it, with two successive candidates on every claimed platform; the recovery
cases repeated on Colima or Docker Engine; an offline first-run test with an image cache.

## D23 — Guard limits (R15)

**Owner/gate:** `geo-guard`, `geo-rules` guard bindings, host guard module, R15 (production
claims also need R12 and R13).
**Type:** planned implementation + evidence.

R15's shadow, enforce and recovery runtime exists and is qualified only by the repository's own
tests ([Explanation §20](Explanation.md#20-guard-r15), [ADR-0020](adr/0020-guard-runtime.md),
[r15.toml](../qualification/cases/r15.toml)). It is not production protection. Left open:
- **Production deployment.** Since M5 ([D44](#d44--guard-production-operation-limits-m5), [runbook](guard-runbook.md)):
  supervision with restart (`geo-guard supervise`, an opt-in login item), credential rotation without downtime, store
  and configuration schema versions with migration, and backup/restore checked with geo-verify, on one machine. Still
  not built: signing of `geo-guard` (D22/D27), distribution of configuration and credentials to other machines, a
  secret store beyond 0600 files, log shipping, metrics and ledger retention policy. R12 and R13 work must still
  precede any production claim.
- **Multi-host.** *Changed 28 Oct 2026 (ADR-0052 slices 8-11):* replicas can share a PostgreSQL store; the race, store-outage and synchronous-failover cases pass locally (not yet on the GCP runner, and not on Kubernetes). The paragraph below describes the SQLite store. Replicas coordinate through SQLite on one file (tested with two `Guard`s and a
  two-process crash test on one machine). A shared network filesystem is not safe for SQLite; a
  second host needs a networked store (or another coordination service) and a new qualification
  of reservations, fencing and approvals across hosts. No leader election, no lease for the
  policy control plane, no control-plane disconnect test beyond the expiry contract.
- **TLS and transports.** TLS to the provider with CA, name and public-key pin checks now exists and is
  tested against the HTTPS stand-in (M3, [D42](#d42--provider-qualified-guard-control-limits-m3)). No
  HTTP/2, no stdio MCP, no SSE streaming responses (the reply is buffered), no WebSocket; one MCP
  streamable-HTTP path (protocol versions of the double, the TypeScript SDK 1.30.1 as the client)
  is exercised. *Closed in code 28 October (ADR-0052 slices 12-14):* TLS in with HTTP/2, optional mutual TLS,
  pooled provider connections, and server-sent event streams (including MCP GET and DELETE and `tools/list`) pass
  through as produced, with the call settled when the stream ends (a stream cut on a call that changes something is
  an unknown outcome). Tests: `transport.rs`, `transport_tls.rs`, `streams.rs`; case `R15-prod-protocols` (not yet
  required). Still open: no stdio bridge (slice 15), no WebSocket, a stream is not counted against the
  calls-in-flight limits once its head is sent, replies are streamed only for operations with no intent and no
  limit, and no real provider was exercised. Tool schema drift is now detected by tool-definition pins (M3, trust on first use; D42).
- **Provider semantics qualified against a stand-in only.** M3 adds a versioned receipt-lookup declaration
  (`ToolContract.receipt`), key lifetime, derived keys, acknowledged-versus-confirmed and background
  reconciliation, qualified for one refund operation against a stateful stand-in modelled on Stripe's documentation
  ([D42](#d42--provider-qualified-guard-control-limits-m3)). No real API has been exercised; provider-side fencing of
  approvals (the R7 expired-approval case) is still reported, not enforced: the provider does not check approvals.
- **Rule coverage.** Only per-call families (argument allowlist, call-bound approval) and
  `at_most_once_effect` with an intent contract are bindable; exclusive effects, effect-requires-
  reading (fencing), state bounds, uniqueness, references, conservation, transitions and
  bounded completion are reported unsupported (an atomic claim shared by every writer, or
  provider coordination, is required). `GuardLimit` is Guard policy, not a rule family: Explore
  does not evaluate it, so "same rule in both modes" holds for the per-call families and
  at-most-once, not for limits. Limits count only calls that go through this Guard; windows use
  the injected clock and are per fixed bucket, not sliding.
- **Approval channels.** The admin port (CLI, workspace) and HMAC-signed notifications. Since M4 approving needs an
  approver from the Guard's directory whose role covers the call (an admin credential alone never approves), with
  limits, time-based escalation and a recheck at use ([D43](#d43--guard-review-and-policy-lifecycle-limits-m4)). There
  is still no email/chat integration and no identity provider; a notification is a shared-secret signature,
  replay-limited by a five-minute window and single state transition.
- **Fail policy scope.** Timeout, stale state (policy expiry only), upstream outage, ledger full and (M5, D44) an
  unreachable or damaged store, an evaluator that panics, a clock that goes back, provider clock skew (reported) and an
  exhausted disk (a free-space floor) are covered. Not covered: a slow clock drift or a forward jump. A per-agent stop
  exists since M4 (D43); the global switch is per Guard and there is no per-tenant scope (one Guard serves one tenant).
- **Recovery scope.** Crash between the provider's reply and the local record, and (M3) a crash
  between the durable dispatch record and the send, are tested with abort hooks; both are
  `dispatched` and settled from the provider's record when a receipt lookup is declared. Background
  reconciliation exists since M3 (every 30 s, lookups only, never a resend). Not tested: crash during a
  rollout, disk corruption, torn WAL on a crashed host (SQLite's guarantees are assumed), reservation
  expiry (an unknown outcome keeps its capacity until an admin or reconciliation resolves it).
- **Bypass.** The Guard cannot see other writers, direct credentials, other routes or other
  hosts; only credential custody and network policy close them. There is no egress
  enforcement, no attestation of which agent holds which credential, and no scanner for direct
  routes; the boundary statement is text.
- **Performance and load.** Measured once on one laptop (M5, Explanation §41): about 29 ms p50 and 33 calls/s through an
  enforcing Guard on loopback; a measurement, not a claim. Thread-per-connection, buffered replies.
- **Setup inference.** One Guard per tool, routes from the tool bindings, one default agent
  credential, `127.0.0.1` ports derived from the project id, an upstream that must be told (or
  guessed from the tool's hosts as port 80). Limits and fail-policy choices come from an optional
  `guard.toml` next to `rules.toml`; nothing is inferred for them. The workspace does not edit
  them. Answering "watch" also enables the rules as CI checks (a review step of the activation
  model); un-watching a rule is not offered in the UI.
- **Packaging and defaults.** `geo-guard` now ships in the candidate and the Desktop app and is found from an
  installed layout ([Explanation §24](Explanation.md#24-shipping-guard-and-prove), [D27](#d27--shipping-guard-and-prove-limits));
  signing and supervision are still open. Host `setup` writes `valid_until_ms: None`, so a Guard deployed through it has
  no policy-expiry contract and `stale_state` never fires until a bundle with an expiry is
  rolled out. The workspace's Playwright suite (`apps/web/e2e/01-refund-agent.spec.ts`, R10's
  file) was edited for the changed navigation (one entry left under "Later") but needs Docker
  and was not run here. (It has since been run in a real browser: [D47](#d47--distribution-limits-adr-0043).)
- **Evidence.** The R4 agents run as host processes (not in containers), with the scripted model;
  no held-out or real agent, no real provider, no Docker run. `R15` cannot exceed `implemented`
  until independently reproduced and production-hardened.

**Trigger:** R12/R13 hardening and release work; a real provider integration; a second host; a
customer or stream asking for limits in Explore.
**Acceptance evidence:** independent integration tests against a provider with an idempotency
and receipt-lookup contract; a multi-host qualification of reservations and fencing; a
production deployment recipe with supervision, rotation and measured latency.

## D24 — Prove limits (R16)

**Owner/gate:** `geo-evidence`, `geo-verify`, the Guard's evidence recorder, host prove module, R16
(production claims also need R12 and R13; independence needs an outside verifier).
**Type:** planned implementation + evidence.

R16's ledger, verifier and incident loop exist and are qualified only by the repository's own
tests ([Explanation §21](Explanation.md#21-prove-r16), [ADR-0021](adr/0021-prove-evidence-ledger.md),
[r16.toml](../qualification/cases/r16.toml)). A chain proves integrity relative to an anchor, not
truth or completeness. M6 ([Explanation §37](Explanation.md#37-reliable-evidence-m6), [D40](#d40--reliable-evidence-limits-m6))
since added durable appends with recorded gaps, encrypted payloads with crypto-shredding, key custody with a Keychain
option and a rotation schedule, export-only reader credentials, retention by age and size with archival, automatic
copies in a second location with staleness and truncation shown, history-aware import of at-most-once incidents and a
collector-validated OTLP export; the bullets below are as written for R16, and D40 lists what remains of them. Left open:
- **Anchors are files.** There is no hosted or automatic external retention: the person saves the
  anchor somewhere else, and `geo prove status` can only compare with the path it was last saved to
  on this machine. An anchor stored beside the ledger protects nothing. Nothing reminds anyone to
  save one, and a lost tail that no retained checkpoint or anchor covers is undetectable.
- **Keys are local files.** A 0600 seed per ledger; no hardware key, no separate custody, no
  automatic rotation schedule, no threshold or multi-party signing. A stolen seed signs anything
  until it is revoked, and revocation is trusted only through anchors that predate it. Recovery
  after a lost key is a new key nothing in the log vouches for.
- **Access is a declared scope.** `Access::Tenant` refuses another tenant's export, payload and
  deletion inside the process, but callers are not authenticated: the CLI and workspace act as the
  admin. There is no per-observer role model and no export authorization workflow.
- **Payloads are not encrypted at rest.** Retained payloads (a Guard call's redacted arguments, the
  policy bundle) are 0600 files with a salted commitment; architecture 20.2 asks for
  access-controlled encrypted storage with a separate retention and key policy. Not built. Redaction
  of arguments is the Guard's credential-shape classifier, so a secret in an ordinary-looking
  field is retained.
- **Retention is deletion on request.** `forget` is the only retention action. There is no time-based
  or size-based retention, compaction, archival of old segments or cold storage, and evidence
  grows without bound; the ledger is scanned whole for status and export (not measured).
- **Ordering is per tenant only.** No order across tenants, ledgers or the Guard and host stores;
  `at_ms` values are the recording process's wall clock and are not causal order. Cross-ledger
  links cite hashes but the two ledgers have separate keys and no shared anchor.
- **What is recorded is what went through the recorder.** The Guard sees only calls sent through it;
  Explore's own record is a campaign summary and a kept regression, not every trial (the artifact
  store keeps trials; it is not this ledger). A provider receipt means the provider answered 2xx to
  the Guard; it is not a receipt lookup and not a confirmed downstream effect. Host appends are
  best effort: a failed append is not retried and is visible only as a missing entry.
- **Exports.** The trace-shaped JSON is `otel_like` and has not been read by an OpenTelemetry
  collector. No compliance mapping, no signed PDF report, no import back from a pack.
- **The verifier ships, and is still one implementation.** `geo-verify` is now in every candidate and linked onto the PATH (D27); it shares its primitives with the writer by
  design; a second, independently written verifier (another language) and an outside review would
  be the independence evidence. Nothing here is a formal security proof or a threat-model review.
- **Incident loop scope.** Exercised live only on a call-local rule (a large refund without
  approval) with the R4 Python agent, on the payments double, in watch mode. An agent task is found
  by matching the call's argument names to a task's input; without one the incident is a property
  replay (only the rule's per-call function runs) even if a run could in principle be built by
  hand. History-dependent rules (an at-most-once duplicate after a retry) import only the single call
  and run with faults on; the earlier calls are not reconstructed. Model behaviour is the
  recorded or scripted stand-in, so an incident caused by a live model's choice is not
  reenacted. Provider state at the time is not recorded by the Guard. `simulation` runs the agent
  on doubles and shows what the rule says; it does not show what the real provider would have done.
  Property replay generates nothing: it runs the rule on the recorded call only.
- **Copying a regression.** After "Keep this check" the regression file is copied next to the
  project's own declarations by the host; a project whose declarations Geometer must not modify
  gets it in its declarations directory, which the person then owns.
- **Desktop.** The Prove screen is exercised by jsdom and axe tests over views captured from the real
  host (one incident's arguments deleted); the reproduced-and-kept flow in that test is a real
  response with the run's result filled in, because a real run needs a container runtime (the live
  case runs it). No browser or native window run. Only the macOS arm64 host is exercised.
- **Evidence.** All cases are `live_owned` (the repository's own tests, one Docker-backed); R16
  cannot exceed `implemented` until an independent party verifies an export against an anchor kept
  outside this machine.

**Trigger:** R12/R13 hardening; a customer or auditor who wants to verify an export
independently; an anchoring service or hardware key; encrypted storage; multi-tenant hosting with
authenticated access.
**Acceptance evidence:** an independent verifier run against a saved export and anchor on
another machine; encrypted, separately retained payload storage with deletion tests; an
authenticated tenant-access test; measured append and scan costs at a stated volume; an incident
imported with history and a live-model change replayed only as a labelled simulation.

## D25 — TLS tool endpoints limits (R11 cell)

**Owner/gate:** `geo-tls`, the gateway's TLS termination, `geo-env` trust injection, zero-configuration
inference; R11 (a cell chosen from onboarding failures). **Type:** planned implementation + measurement.

Hard-coded `https://` provider endpoints are answered by a TLS-terminating gateway with a per-environment
test CA trusted inside application containers only
([Explanation §22](Explanation.md#22-tls-tool-endpoints-r11-cell),
[ADR-0022](adr/0022-tls-tool-endpoints.md)). What it does not do:

- **Clients that cannot be served are reported, not served.** ALPN is `http/1.1`: HTTP/2-only clients and gRPC,
  certificate pinning (a fixed fingerprint, a bundled trust store such as `certifi` used explicitly),
  mutual TLS and a server name the environment has no certificate for. The gateway counts them
  (`/__geo/tls`, the explore report's `tls` section); static inference keeps such hosts unresolved with the reason.
  Detection of pinning at run time is by the client's alert or a close after the handshake, so a client that
  pins and then quietly falls back to another host is not distinguishable from one that never called.
- **JVM and other keystores.** The CA reaches OpenSSL-style bundles (Debian/Alpine/RHEL paths), the
  variables Node, Python, curl, Go, Deno, git and the AWS CLI read. A JVM keystore (`cacerts`), .NET's
  store and runtimes that ignore the bundle are not populated.
- **Trust files, not a trust store.** The system bundle files are overwritten in the container (there is no egress
  for public roots to matter). A container whose bundle lives elsewhere and that reads no variable is
  untrusted; the failure shows as `client_rejected_certificate`.
- **Fidelity of what answers.** TLS is the test CA's, not the provider's (no certificate transparency, OCSP,
  provider-specific ciphers). Doubles answer with the provider description's examples. The diff media type and
  the reviewer's JSON model answer that this entry used to list as gaps are closed by
  [ADR-0025](adr/0025-zero-configuration-fidelity.md) (limits in [D28](#d28--zero-configuration-fidelity-limits)).
- **Inference is a guess with a label.** Library defaults and API-looking constants are `source_code`, `likely`.
  A project naming more than two API constants is treated as a catalogue and none is bound (an agent that really
  uses three providers by constant is not simulated). Node Actions that insist on https keep their https default.
  Other HTTP clients' defaults (Slack, Google APIs, ...) are not recognised beyond constants.
- **Non-HTTP protocols.** IMAP and SMTP (the Stripe support agent) remain reported gaps; a TLS-wrapped protocol
  other than HTTP/1.1 is not terminated.
- **Build prerequisite.** The gateway links `ring`, which compiles C for the static musl target: `zig` (or a
  cross compiler in `CC_<triple>`) is needed to build `geo`; it is not needed to run it. Release scripts and the
  clean-build check gain that prerequisite.
- **Race window.** None for the CA files (copied before the container starts); the environment variables are
  set at creation. Trust for containers started outside the environment (a process run with `docker run`) is not
  provided.

**Trigger:** a client class that matters (JVM, HTTP/2) among enrolled agents; a pure-Rust crypto provider mature
enough to drop zig; agents whose calls need richer doubles than D28 provides.
**Acceptance evidence:** a live run of a JVM and an HTTP/2 client with per-class results; agents from the corpus
reaching an effect through a TLS endpoint with the effect proven from the double's ledger.

## D26 — R12 evaluation limits

**Owner/gate:** R12 (independent usefulness), with R11/R13 for cohorts and installs. **Type:** measurement gaps.

The harness ([Explanation §23](Explanation.md#23-independent-usefulness-evaluation-r12),
[ADR-0023](adr/0023-r12-evaluation-and-freeze.md)) measures; these limits bound what its numbers mean.

- **Labels are not independent.** Every label was written by the implementer from the pinned source (`independent =
  false`). Precision is an implementer-labelled figure. Most findings in the development run have no label at all.
- **The held-out run is one shot on six repositories** (two agents, four services) that were only pinned from
  metadata. Six is too few for confidence intervals, and the held-out agents may fail onboarding, which is a result.
- **No external users.** No person outside the project has run a candidate; "setup interventions" are questions the
  host asked and files kept, not a user study or time to first value for a real person.
- **Cohort size.** Two independent TypeScript and two independent Python agents were the plan's floor; the development
  agents include one parity pair and one mixed repository (see agents.toml), and several onboard to a failure. A
  claim about usefulness would need a much larger cohort with intervals.
- **Models are stand-ins.** The agents' model calls go to the recorded double or the scripted stand-in; no live model,
  so nothing about model-caused defects. Tokens and money are 0 by construction.
- **Baselines are Geometer's own.** Equal-budget comparison is against the projects' tests and unguided random search
  in the same tool; there is no comparison with Keploy, API fuzzers or concurrency tools (qualification.md section 4).
- **Cost.** Container CPU/memory and image peaks are 10 s samples; peak disk during a run is not measured; one machine.
- **Seeds.** Three seeds for the random arm; the default arm is deterministic and run once.
- **Scaffolded onboarding** keeps qualification-written environment files; only the bare mode is zero-config.
- **Itemised problems wait for the next freeze (17 October 2026, Explanation section 43).** `geo ci` now lists every
  problem it counts and the harness itemises each one, adds a "not itemised by geo" finding for any count without a
  row, and states failed onboarding and the finding denominators. The frozen development and held-out reports predate
  this; they are not regenerated, and `r12_freeze.py check` reports `r12_eval.py` changed until a new freeze.
- **Tests arm** counts failing tests as findings; a failing test may be an environment problem, and no arm's
  "finding" is a verified defect without a label.

- **Not run.** The full development evaluation and the held-out evaluation are pending (the owner paused them). The
  committed report is partial (10 entries, product 036290a) and superseded. No freeze exists.
- **Running it remotely (implemented, D29).** `tools/gcp/qual.py plan --commit <sha> --r12-dev` shards the development split by
  entry over spot VMs of the GCP runner (ADR-0026): items (1) work unit per entry, (3) per-VM homes and per-VM pins and (7) the
  archive of the commit are covered, (2) is met by one VM per unit set (the lock is off), (4) hardware is recorded in
  `meta/task-N.json`; (5) the image tag is not yet in the freeze digest and (6) the merge step is `qual.py collect` + `r12_eval.py
  report`. Arms within one entry stay serial. The held-out run is `qual.py heldout --commit <frozen> --yes --once`: on-demand VMs,
  no retries, a create-only started marker per repository, the freeze verified on the VM from a history bundle; a partial entry is
  recorded incomplete and never rerun. Untested on GCP.
- **Serial runner.** The harness runs one repository, one arm at a time, holding the shared live lock around each Docker
  invocation, on one machine; a full development pass took over three hours for 10 entries (three random seeds
  multiply the explore cost). To run it on a CPU/parallel or remote runner these would have to change (not implemented):
  (1) a work-unit interface: `run_row` split into independent (entry, arm, seed) units with their own result file, so
  units can be scheduled and resumed by any worker; (2) the lock replaced by per-worker isolation (a unique Docker
  context or host, unique container/image namespaces and ports), since `geo gc` and image accounting assume one
  Docker; (3) per-worker homes and the corpus cache pinned and fetched per worker with the pin verified; (4) cost
  fields recorded per worker with its hardware, since wall time, CPU and memory are only comparable on the same
  machine (and equal budgets must be wall budgets on equal hardware or trial budgets only); (5) the freeze digest
  extended to the runner image or toolchain versions; (6) a merge step that builds the report from the units'
  results and refuses partial denominators; (7) the geo binary shipped to each worker at the frozen product commit;
  (8) the timing streams timestamped on the worker.

**Trigger:** independent labelling, an external pilot, a larger cohort (R11/R12 breadth).
**Acceptance evidence:** labels by a person who did not write the detectors, on disputed intent separately; at least
two external users running a candidate with recorded interventions; a cohort with intervals; a live-model tier.

## D27 — Shipping Guard and Prove limits

**Owner/gate:** release tooling, host bundle and guard modules; R13 (extended to Guard and Prove), R15, R16.
**Type:** planned implementation + evidence.

A candidate ships `geo-guard` and `geo-verify` as digest-listed artifacts of the adapter bundle (CLI install and
Desktop app); the host resolves and re-checks them; the installer links them; upgrade and rollback leave Guard and
evidence state alone ([Explanation §24](Explanation.md#24-shipping-guard-and-prove),
[ADR-0024](adr/0024-shipping-guard-and-prove.md)). Left open:
- **Supervision.** Since M5, `geo-guard supervise` (and `geo guard start --supervise`) starts a crashed Guard again
  with backoff, and `geo guard login-item --confirm` writes a LaunchAgent for login (never loaded by Geometer;
  [D44](#d44--guard-production-operation-limits-m5)). The default `start` is still unsupervised, and the installed
  flow did not exercise the supervisor or the login item.
- **Signing.** As D22: digests detect damage and a mismatched piece, not a deliberate replacement of a program and
  the manifest together. `geo doctor` cannot restore a damaged `geo-guard` or `geo-verify` (the host does not embed
  them); the fix is to install again.
- **Guard state versions.** Since M5 the store (schema 4) and configuration (schema 2) are versioned, migrated and a
  newer one is refused (D44). Only migration from the pre-version R15 schema was tested, not a store written by one
  installed candidate and read by another; rolling back the software means restoring the backup taken before the
  upgrade. Store records made after the upgrade (including the rule reviews "Set up Guard" writes) are set aside by a
  host rollback (mechanism, not separately measured).
- **Uninstall stops Guards without asking.** It ends every Guard whose pid file it finds under the home and whose
  process is `geo-guard`, and says so. A Guard started some other way (another home, a hand-run process) is not
  found. There is no option to keep them running.
- **What the installed flow does not show.** The Desktop window was not clicked (D17: no WebDriver for WKWebView); the
  flow drives the installed app's own loopback API, which the window uses. The refund calls are made by a script
  with the agent's credential against a Python payments double, not by the R4 agents (their process tests need no install
  and run in R15-live-agents). Real providers, TLS upstreams, multi-host and production load are D23.
- **Standalone verifier on other hosts.** `geo-verify` is built for macOS arm64 only. A person who wants to verify on
  Linux or Windows would build it from source; there is no prebuilt binary or package for them. (Linux x86_64 and
  aarch64 builds now exist, digest-listed and run in containers: [D47](#d47--distribution-limits-adr-0043). Windows
  and signing remain open.)
- **Rerun scope.** The Docker-backed two-candidates check was repeated once with these binaries (27 checks); it
  is the implementer's own run on one machine, like the rest of R13. The whole-tree requalification is separate.

**Trigger:** supervision or a login item is asked for; Guard's store gets a schema change; signing arrives (D22); a
second platform is built. **Acceptance evidence:** an installed candidate whose Guard is restarted after a kill and after
a login without the person acting, with the fail-policy behaviour of the agents measured; a Guard store upgraded
across two candidates with its ledger verified against an earlier anchor; a signed candidate whose program signature
is checked before it starts.

## D28 — Zero-configuration fidelity limits

**Owner/gate:** recording double, model stand-in, inference, host; R12 (setup interventions) and the R11 cell's
fidelity gaps. **Type:** planned implementation + measurement.

The tool world now answers in the form agents ask
([Explanation §25](Explanation.md#25-zero-configuration-fidelity),
[ADR-0025](adr/0025-zero-configuration-fidelity.md)). What it does not do:

- **Content negotiation reads what a description says.** One provider is vendored. GitHub's structured
  description declares diff/patch only on commits and comparisons; for the pull request it says so in prose
  ("pass the appropriate media type to fetch diff and patch formats"), which the vendoring script reads
  (`media_described`). Only text forms of kind diff and patch are generated (`.raw`, `.html`, `.sha`, `.text+json`
  are not); the text comes from `filename` and `patch` of the files data (added/removed files get the git headers;
  no `index` line, no rename or mode changes, binary files without a patch are left out). Text is not generated for
  an operation whose files data was trimmed out of the double's size budget; it then stays JSON. Quality values and
  wildcards are read simply (the first acceptable entry decides).
- **The model stand-in fills a shape; it does not review.** Its answers are synthetic (`synthetic: <field>`,
  `false`, `1`, one array element) and say so in the completion; a reviewer's "comment" is not a finding about
  the code, and an agent that validates the content (line numbers inside the diff, a comment that matches the
  code) may reject it. Shapes are read from `response_format` `json_schema`, a schema or an example in the prompt.
  A prompt whose shape is prose only, YAML, XML or a function-calling tool used as the answer channel is not
  filled (tools are toured, as before). `json_object` with no shape is not filled. OpenAI chat completions and
  the Responses API are answered, and (28 Oct 2026, real-agents slice 6) so are Anthropic Messages
  (`POST /v1/messages`, whole and as `message_start` ... `message_stop` events, tool_use/tool_result pairing, a
  forced tool, `output_config.format`) and Gemini `generateContent` / `streamGenerateContent` (function calls
  paired by name, `responseSchema`). Not answered: Gemini's Live API and Vertex paths, Bedrock, Anthropic's batch,
  files and token-counting endpoints, server tools (web search, code execution: such tools are left out of the
  request the stand-in sees), extended thinking blocks and citations, and prompt caching (a `cache_control`
  mark is ignored). Usage counts are zero. Generated images point `ANTHROPIC_BASE_URL` and
  `GOOGLE_GEMINI_BASE_URL` at the stand-in; a client that hard-codes the provider's address and ignores those
  settings is reached only through TLS interception (HTTP/1.1 clients). A different model (or none)
  would have answered differently: nothing here says how a model behaves, and a run with a real model is not
  claimed. The answer is labelled "answered by the stand-in in Anthropic format; no Claude model was asked".
- **The MCP listing is not gateway traffic.** It is a shell probe run by a sandbox exec in the agent's container; no
  Geometer gateway sees it and nothing records it as an observation. *Changed 28 Oct 2026 (slice 8):* in a generated
  framework image the agent's own run of a stdio server goes through a bridge (below); the one-off listing probe
  itself is still a plain exec.
- **The stdio bridge (slice 8, 28 Oct 2026).** In a generated Mastra or OpenAI Agents SDK image the project's JSON
  MCP configuration is overlaid so that each `run` or `install` server starts behind
  `geo-mcp-bridge.mjs` / `geo_mcp_bridge.py`. It was built as a script of the in-process hook family, not as a
  `geo-gateway mcp-stdio` subcommand: the gateway binary runs in its own containers and is not in the agent's image.
  It reports through the same in-process routes, so `tools/call` is offered to the tool world before the server
  sees it (observed, held, lost request / lost reply enacted) and the outcome is reported; `tools/list` registers
  the tools. Not done: a project's own Dockerfile or Compose image (the overlay needs the derived-image work of
  [D45](#d45--in-process-tool-observation-limits-adr-0042)); servers declared in source dictionaries or image
  heredocs (reported as not bridged); `tools/call` requests are processed one at a time; resources, prompts,
  sampling and server-to-host requests are relayed without being observed; what the server does to files or
  databases is "observed call, effect unknown" unless a service the tool world answers confirms it; a host that
  sends a `tools/call` before its `tools/list` completes is held for at most three seconds; an MCP host that scrubs the
  environment is served by the address baked into the image; when the agent's own function tool wraps an MCP call, the
  call is offered twice (by the framework hook and by the bridge). Only a scratch OpenAI Agents SDK project was run
  live; the `npx` / `uvx` install lines were not run (no network build was made).
- **`npx` / `uvx` servers (slice 9, 28 Oct 2026; decision: automatic, version and hash recorded).** In a generated
  image a plain registry package (`npx -y pkg@1.2.3`, `uvx pkg==1.0`, `uvx --from pkg tool`) is installed at the
  build step with `npm install -g` / `uv tool install` (the only moment the network is used), its version and
  integrity are written to `/geo/mcp-installed.json` (npm: the lockfile's `sha512`; PyPI: sha256 of the installed
  `RECORD`), and the image is set offline (`npm_config_offline`, `UV_OFFLINE`). The bridge reports that record with
  the run. Still refused: git, URL and path specs, `npx -p` / `-c`, `uvx --with`, `docker run`, anything with a
  credential-looking variable or flag, remote URLs, and a launcher whose runtime the generated image lacks (`uvx` in a
  node image, `npx` in a Python image). An unpinned package is installed at whatever version the registry gives at
  build time, so two builds can differ (the recorded version says which); the version is not yet shown in the
  report's server list, only in the tool world's run record. A package that downloads further files when it starts
  fails offline, and says so.
- **MCP servers: what is run, and how a listing is used.** Only stdio servers that run an interpreter on a file of
  the project or its image, with no credential-looking environment, header or flag, are started, inside the
  sandbox only, bounded to 25 s, once per baseline. Declarations are found in JSON configuration files, image
  heredocs and source dictionaries; YAML, TOML, `package.json` and framework configuration are not read. A server
  a script or a Compose service starts, a server that needs an installed program (`my-server`), `npx`/`uvx`/
  `docker run` launchers and remote URLs are refused and reported, and the question stays (*slice 9: a plain
  `npx` / `uvx` package of a generated framework image is installed at build instead, see below*). The listing applies to the
  project's only MCP endpoint (a listing names a server, not a host): with two MCP endpoints nothing is
  assigned. tools/list pagination and resources/prompts are not read. A stdio server the agent starts itself
  makes its own calls outside the double (nothing observes them; *changed in a generated framework image, slice 8*). Whether the sandbox run of an interpreter on
  the project's own script is safe enough for untrusted code is not argued: it has the agent's container, no
  egress, a timeout, and runs only what the project's own configuration names.
- **Ask once is per project path.** Answers are keyed by the project path and their question digest (id, wording,
  reason), not by content: moving the project asks again; a question that never changes wording keeps its answer
  even when the correct answer changed. Answers given before digests existed are adopted as they read.
- **Unlisted MCP servers stay empty (R12 development, expected).** tiny-agents (ts, py, scaffolded) and the stripe
  toolkit reach their MCP endpoint but commit no effect: the server's tools are not in the project, the question's default is
  "skip", so the double lists none and the stand-in tour has nothing to call. Teaching the stand-in to invent tools
  would be fiction; a description of the server (or an answer) is the only honest source.
- **Not measured.** The results are one run per agent on development-split repositories; ai-codereviewer's second
  behaviour (duplicate reviews on redelivery) appears only if the agent has one under these runs (the report
  says). No claim about held-out agents; R12's frozen evaluation counts interventions.

**Trigger:** a second provider vendored; a held-out or new agent whose shape or media type the readers do not
handle; R12 measurements naming a class of asked questions this could remove.
**Acceptance evidence:** a live run per enrolled agent with its questions, effects in the double's ledger and
findings (the R12 report), and unit cases for each new reader.

## D29 — Remote qualification runner limits

**Owner/gate:** operations (qualification and R12 runs). **Type:** tooling limits. Design: [Explanation §26](Explanation.md#26-remote-qualification-runner-gcp), [ADR-0026](adr/0026-gcp-qualification-runner.md).

- **Validated on a small run only, then one whole-tree run.** The image, one Batch job, collect and the platform labels were
  exercised with R1 and `R7-live-lost-ack`; the first whole-tree run (`requal1`) failed 14 cases, all Linux differences, fixed
  in `ops/linux-fixes` and listed under "Linux differences" below. The R12 development split (`--r12-dev`) and the held-out
  path have never run on GCP.
- **The runner needs the Docker buildx plugin.** The image has the docker CLI (client only) and, besides the compose plugin,
  `docker-buildx` (v0.20.1) with `DOCKER_BUILDKIT=1`. Without it `docker build` silently falls back to the legacy builder,
  which rejects `FROM --platform=${BUILDPLATFORM}`, heredoc `RUN`s and `--mount` (six cases failed on it). geo shells out to
  `docker build`, so it needs BuildKit on any Linux host; a build that fails for this reason now says so in plain words
  (`buildkit_hint` in `geo-env`), it does not silently succeed. Docker Desktop on macOS always has BuildKit.
- **Linux differences found (run `requal1`).** (1) Gateway record mode committed its tape entry after the last chunk reached the
  client, so a fast client could read the tape one entry short (never seen on macOS); the entry is now committed before the
  terminating chunk. (2) `geo-guard`'s agents tests ran `npm ci` into one shared directory from parallel test threads; now one
  install per process behind a `OnceLock` with a completion marker. (3) The dependency cache captured files by modification time
  only, and dpkg unpacks files with the package's old mtime, so a cache of `apt-get install make` held the dpkg database but
  not `make`; capture now also takes files whose inode change time is newer (GNU `find -cnewer`; busybox lacks it, so Alpine
  sandboxes still use mtime). The sibling parallel test made the hit likely on a fresh host and the SIGINT test then never
  saw its sandbox run. (4) The runner tree is a `git archive` with a throwaway index and no commit; `tools/test_r12.py`'s freeze
  test runs `git rev-parse HEAD`, so `task.py` now makes a snapshot commit of the archive (same tree, not the product commit).
- **Not independent, not the claimed platform.** Evidence from the runner is Linux x86_64 on Ubuntu containers over a Debian VM;
  the gates' claimed platform is macOS arm64. It shows cross-platform behaviour of the same commit, not release evidence.
- **Eight concurrent VMs.** The region's `IN_USE_ADDRESSES` quota is 8 and the VMs need external addresses; more parallelism
  needs a quota increase or a NAT (new resources, needs approval). E2 CPUs are limited to 24, hence N2.
- **Cost figures are estimates** from list prices and Mac durations; the worst case assumes every VM runs to its bound. Spot VMs
  can be preempted: a task retries (up to 2) and skips cases whose status marker exists, but a case interrupted mid-run restarts.
- **Local half is manual.** `local_shard.sh` must be run on the Mac; 14 cases (private checkout, macOS release/Desktop, local model,
  donor material) cannot move. Two of them, `R0-clean-build-without-donors` and `R0-donor-recovery`, could be reworked for the
  cloud, but they check this machine's sibling directories.
- **Held-out details.** The started marker lives in the bucket with a 30-day lifecycle; copy it into the tree when the run happens.
  The path uploads a `git bundle` (monorepo history only) so the freeze check can find the frozen product commit; confirm that with
  the owner first. An incomplete entry is reported, never rerun.
- **Prebuild is opt-in** and gives little (compile 104 s). An image change invalidates caches.
- **Diagnosis needs a paid job.** Failures are debugged with `qual.py debug` (one spot VM) and `diag/` docker events.

**Trigger:** the first full run, a quota change, or a cloud-only failure.
**Acceptance evidence:** a full requalification and an R12 development run collected, checked and compared with the Mac, with wall
time and cost recorded per run.

- Cases in one runner task share a tree. Until 30 September a case could leave untracked files that entered a later
  case's inputs digest (R1-core-purity, R7-core-purity, R15-operations and R16-effect-separation were stale after
  requal2). The runner now restores the snapshot (`git checkout -- .`, `git clean -fd` except evidence) before
  each case. The tests that leave files behind are not yet identified; `git status` after a local test run finds them.

## D30 — Explore performance limits

**Owner/gate:** geo-env, geo-host, gateway; R13 (performance). **Type:** limits and unfinished options of
[Explanation §27](Explanation.md#27-explore-performance) / [ADR-0027](adr/0027-explore-performance.md).

- **Pulled images are still removed after every run (owner decision needed).** A fresh machine or CI runner pays
  the base-image pulls each run. Keeping them (a home-independent ledger with last-used times, collected by
  `geo gc` under an age and size policy) conflicts with the standing rule that Geometer removes the images it
  pulled after each run, so it was not done. Built images are already warm through Docker's layer cache
  (`build_ms` of the refund fixtures was 8 s on a repeat run; not measured on a cold daemon).
- **Parallel trials not built.** N isolated copies of the world would multiply containers (10 or more each) in an
  8 GB Docker VM that other streams share; sizing and isolation (network names, ports, the pull ledger) were not
  worked out. Per-trial cost is now mostly the agent's own run, so the gain is bounded by agent time and cores.
- **Provisioning is unchanged.** Starting the tool world is sequential (about 23 s of 70 s for the refund
  fixtures, 11 s for the domain agent), onboarding took 37 s for the domain agent (debug build, not measured on a
  release build), and the domain agent's image and pulls are cold-start costs. Parallel tool-world start needs the
  environment state split per tool.
- **Debug builds.** All timings are `target/debug` on one laptop with Docker Desktop; host-side work (parsing,
  hashing) is larger than in a release build, container time is not. No speed-up is claimed for other machines.
- **In-place reset proves less about memory.** The keepalive process is reused; its memory, kernel state outside
  the checks and the mtime/mode of directories that changed are not observed. The keepalive recogniser is a list
  (`sleep`, `tail -f /dev/null`, trap/sleep/wait shells); other idle forms are recreated. A container with a
  volume, a mount, a changed image file or a runtime-generated file the host cannot restore is recreated.
- **Dependency cache limits.** Installs are assumed additive (a deleted file is not deleted on restore);
  dependencies resolved without a lockfile stay as first installed until the entry is 30 days old or pruned;
  filenames containing newlines are not captured; generators are not cached; one entry above 2 GiB is not stored.
  The cache is unverified for a large tiny-agents-class install (only genai-code-review's 165 MB was measured).
- **Event-driven quiescence is partial.** Offers, acknowledgments and settlements wake the host at once; an
  actor's exit has no event and is polled every 15 ms. Activity no gateway sees (a process computing, a
  database-only step) still ends only by the process exiting or the 20 s stall bound.

**Trigger:** the owner decides on image retention; a run where provisioning or onboarding dominates; a fixture
whose agent container is not a keepalive.
**Acceptance evidence:** per-phase before/after on a cold Docker daemon and a release build; a parallel-trial run
with identical findings; a larger cached install restored in a fresh home.

## D31 — Remaining live fault class limits

**Owner/gate:** gateway + recording double + host (live adapter), R7 (extends beyond the exit; then R11 for breadth).
**Type:** planned implementation + evidence.

The lost request, the partial effect, ack loss with consumer-side redelivery and crash/restart are live
([Explanation §28](Explanation.md#28-remaining-live-fault-classes),
[ADR-0028](adr/0028-remaining-live-fault-classes.md)). What they do not do:
- **Classes still not live.**
  - `duplicate_delivery` (a request that reaches the provider twice, a transport retry) is refused as a scenario class.
  - No partition, latency or clock skew, and no fault on a boundary other than HTTP tool calls (a database
    statement, a broker that is not a recording double).
- **Broker semantics.** The broker double keeps a message until it is deleted; there is no visibility timeout, no
  nack or requeue, no delivery count and no ordering guarantee beyond the collection's order. Redelivery comes from a
  lost acknowledgment (the request never reaches the broker) or from a consumer that crashed before acknowledging. A
  lost acknowledgment is a dropped request, not a lost reply to an acknowledgment the broker processed (that is the
  ordinary lost reply and duplicates nothing).
- **Crash scope.**
  - A crash is offered only where an actor is held at a gateway call and has already had a call permitted, once per actor
    and trial (`crash_budget`). A crash inside a call (request sent, reply not read), before the first call, at exit
    or in the middle of a computation between calls is not offered; a crash before the first call is a later start.
  - The restart is immediate, from the same command, in the same container: no delay, no different environment, no
    supervisor policy, no restart of a service that is not an actor and no crash of a database or a tool double.
  - What survives is the tool doubles' state and the container's disk; process memory does not. A worker whose
    durable memory is a local file (not a tool) survives it too but the file write is not a decision point.
  - The kill finds processes by an environment marker in `/proc/*/environ`: it needs `sh`, `tr`, `grep` and readable
    `/proc` in the container and the same uid. Otherwise the permit fails and the trial is invalid, never a wrong
    verdict.
  - A crash's footprint is every tool namespace with unknown scope and its causality is unknown, so reductions prune
    little around it and source-set DPOR falls back where causality is unknown.
- **Partial effects.** Only the recording double commits part of an operation (`parts`); the prefix is the first
  `max(1, n/2)` parts, not every strict prefix, and the reply is lost (there is no partial effect followed by a provider
  error). A database transaction that commits some statements is not modelled.
- **Lost request.** It is a closed connection with nothing forwarded; a client that would wait out a timer is not
  simulated (the client sees the same socket error as for a lost reply).
- **Small fixtures.** Each scenario has one or two actors and two to seven calls, searched exhaustively within depth 8
  (3 to 19 schedules; 10 for the two workers under crashes). The reductions were run live over one scenario per class,
  not over every fixture. Larger fixtures need the reductions and bounded reach reporting.
- **Evidence.** The effect evidence is the recording double's own ledger, not an independent observation of a real
  provider. A lost-request violation needs a rule that can see the premature effect: here a dispatch-time reading
  (`refund_issued`); there is no rule family for "an effect that never happened".
- **Not covered by the claim.** None of the new cases is a required case of R7; the gate's status does not depend on
  them.

**Trigger:** a broker with visibility timeouts or nacks; a transport that duplicates requests; a service (not an actor)
whose crash matters; a crash inside a call; a rule family for a missing effect.
**Close with:**
- a broker double with visibility timeouts and nack/requeue, redelivery as its own alternative, a live_owned case with a
  handled control;
- `duplicate_delivery` as a gateway alternative (deliver twice) with a case whose violating variant is a non-idempotent
  provider call;
- a crash inside a call and a crash of a non-actor service, with the receipt-lookup handled variant;
- the reductions live over every new fixture with parity against the exhaustive search.

## D32 — Live model-upgrade limits

**Owner/gate:** host + replay + models, R9 (Q56); R12 for independent agents.
**Type:** planned implementation + evidence.

The live model-upgrade check ([ADR-0029](adr/0029-live-model-upgrade-checks.md),
[Explanation section 29](Explanation.md#29-live-model-upgrade-checks-q56),
[upgrade.rs](../crates/geo-host/src/upgrade.rs)) is built and evidenced on one fixture. Limits:
- **Sampling, not enumeration.** A few seeds of a model on a few scenarios say nothing about the rest of its
  outputs. No size of sample is justified by a measurement; the defaults (one sample per scenario, three turns) are
  choices. A `changed_rules_satisfied` or `same` sample is not a pass, and the report has no verdict.
- **The old model is the recorded stand-in, unless `--from` names a backend.** *Resolved in part by R18
  ([D36](#d36--agent-model-check-limits-r18), [Explanation section 33](Explanation.md#33-agent-model-check-with-a-real-baseline-r18)):
  `--from <backend>` asks that current model fresh and records its answers as the baseline; what remains is in D36.*
  With the default `--from stand-in` (the project's recorded stand-in, answering from the task's JSON or a supplied
  conversation) "same" still means "same as the deterministic stand-in". A supplied tape file cannot be the baseline.
- **The application is fixed.** The recorded-output replay runs on the same checkout as the baseline. A changed
  application checked against the old model's recorded outputs (the plan's "application regression" on a new
  revision) is `verify` (section 16) with the scripted stand-in, not this flow, and a recorded tape has not been
  used with a changed revision (the pins make it incompatible).
- **One turn at a time.** Later turns are asked about the agent's actual next request after a fresh verified reset;
  an agent whose request contains something that differs between trials (a time, a random id) makes the sample
  unknown. `--max-turns` cuts long conversations (reported truncated). Streaming, parallel tool calls the model
  splits across turns and agents with several model calls per turn are handled only as far as the fixture agents
  exercise them (the tape parser reads streamed and non-streamed answers; no test streams).
- **Model behaviour outside seeds.** Ollama with temperature 0 and a seed is repeatable on one machine; other
  hardware, quantisations or versions are not promised. Only the recorded digest attributes a result to a model
  version. Thinking models run with `think:false`, so their reasoning mode is not exercised.
- **Seeds add little at temperature 0.** Every call uses temperature 0 and a seed; Ollama then gives the same
  answer for the same request on one machine and the scripted backend ignores seeds. `--samples n` therefore mostly
  repeats one answer, and the report says so when n > 1 (that claim is not covered by any test yet). Diversity would need a sampling temperature, which is not
  offered until a measurement justifies a claim about it.
- **Scenario faults off.** Lost replies and virtual timers are not offered in a model-change check, so a new model's
  interaction with a retry after a lost reply is not explored (Explore with the scripted model is R7).
- **What a class compares.** "Changed" is different chosen calls (name and canonical arguments) or different
  provider effects; a different message text, an added read the ledger does not record or a different order between
  actors that does not change the effects is not a change. Rules are the approved and declared ones; a model
  change that violates no written rule is `changed_rules_satisfied`, never "fine".
- **Local models only, by construction.** *Changed by R18 ([D33](#d33--model-provider-limits-r18)): the boundary also accepts the
  customer's own hosted model with their consent (scope `check`); cloud names are still refused.* The text below describes
  R9: a hosted model comparison was outside what this product did without an owner decision.
  The smoke run used qwen3:8b on macOS arm64 once; it is a local case, not required, and not repeated on GCP
  (no model there).
- **Memory.** The model is loaded per call (`keep_alive` 0) and unloaded; each call pays the load. A long check on
  a small machine competes with Docker for RAM, so live gates and the model are not run together.
- **Workspace.** *Changed by R18 (D36): the action names the current model, shows the estimate first and asks the
  agreement per hosted host.* It takes a model name, a sample count and a budget; scripts are CLI options. The result page shows each scenario's class in words, not the per-call transcript (it is in the
  store and the report JSON). Playwright is not extended for it (component tests and axe only).

**Trigger:** an owner decision to compare against a hosted model, a supplied real tape as the baseline, or an
agent whose scenarios need faults during the check.
**Acceptance evidence:** a run with a real recorded tape as the old model; a measurement of how classes vary across
seeds and temperature on the same fixtures; a changed-checkout recorded replay; a Playwright flow of the action.

## D33 — Model provider limits (R18)

**Owner/gate:** models + host + replay, R18 (Q56).
**Type:** planned implementation + evidence.

The provider boundary for hosted models ([ADR-0030](adr/0030-model-providers-keys-consent.md),
[Explanation section 30](Explanation.md#30-model-providers-keys-and-consent-r18),
[openai.rs](../adapters/models/src/openai.rs)) is built and qualified against an in-process stand-in server and one local
Ollama. Not built:
- **No real hosted provider was called.** Wire compatibility with OpenAI, DeepInfra and other providers is shown only by
  the stand-in and by Ollama's `/v1`. Providers differ (`max_tokens` against `max_completion_tokens`, `seed`, `response_format`,
  tool-call shapes, usage fields); a real smoke run is a local case that runs only with owner approval (plan R18 step 6).
- **The gateway has no default URL.** `geometer:<model>` is `unavailable` until configuration gives one; its sign-in, entitlement and
  metering are the gateway stream's. The client reads `GET /models` as documented in Explanation section 32 and is tested end to end against the gateway (`R18-gateway-client-e2e`).
- **Keys off macOS.** A 0600 file in the Geometer home, not a Secret Service (Linux) or Credential Manager (Windows). The
  Keychain path is exercised only by an ignored test (`the_macos_keychain_keeps_a_key_by_provider_host`, run by hand once on
  1 October 2026: store, load, delete, no prompt), not by a required case, because an unattended run would touch the
  login Keychain.
- **No streaming, no provider-specific APIs.** Only chat completions, one request per connection, no redirects, no proxy
  settings, no retries beyond one request without `response_format`. Anthropic-, Gemini- and Bedrock-style APIs are not offered
  to a *real* hosted model check (an OpenAI-compatible gateway in front of them works). The stand-in does answer
  Anthropic Messages and Gemini `generateContent` since slice 6 (see D28); that is not a call to Claude or Gemini.
- **No version for a hosted model.** Results name the provider and the model; nothing attests which weights answered.
  A provider that returns a stable model revision could be recorded; none is read today.
- **Estimated tokens before the call.** The prompt estimate is characters divided by four; a provider's tokenizer can differ
  by tens of percent, so a token or money budget is a ceiling on the estimate before the call and on the provider's counts
  after. A provider that reports no usage is marked estimated and its cost comes out as an estimate or unknown.
- **Consent is per host and scope, not per project or model.** Consent stored in the home applies to every project of that
  home; there is no expiry and no "ask again when the host changes" beyond the host being part of the key.
- **Environment keys are trusted as given.** `GEO_MODEL_API_KEY` is sent to whichever consented host is called, so a CI job that
  consents to two hosts sends the same key to both unless `--model-api-key-env` differs per call.
- **Real baseline recording** is built ([D36](#d36--agent-model-check-limits-r18)); the Desktop setting and the gateway are other R18 streams.

**Trigger:** owner approval of a provider account and gateway hosting, or a customer on Linux or Windows keeping keys.
**Acceptance evidence:** a real-provider smoke run (approved, local case); a Secret Service and Credential Manager store; a
measured tokenizer error per provider; a provider-specific wire test if a non-OpenAI API is added.

## D34 — Model setting and local model limits

**Owner/gate:** host + Desktop, R18 (step 2).
**Type:** planned implementation + evidence.

- **macOS only.** The pinned Ollama release is macOS (`ollama-darwin.tgz`). Linux archives are `.tar.zst` and need zstd;
  Windows has no Desktop app. **Trigger:** a Linux or Windows Desktop.
  **Acceptance:** pins for those platforms and a fake-release case per platform.
- **No GPU detection.** Memory is the only gate; a machine with enough memory but no usable GPU is slow, not refused.
  **Trigger:** slow-model reports. **Acceptance:** a measured check before the download.
- **One downloadable model.** Only qwen3:8b is pulled; other installed models can be chosen by name. **Trigger:** the
  owner's choice of another model (R18 measurements). **Acceptance:** a manifest entry with size and memory, and a
  comparison on the development split.
- **Sizes are recorded, not looked up.** qwen3:8b is about 5.2 GB in the manifest; the real size is whatever the registry
  serves. **Acceptance:** the manifest check against the registry at pin-update time.
- **A crash can orphan `ollama serve`.** A server Geometer started is stopped when the process that started it ends
  normally. **Trigger:** a reported orphan. **Acceptance:** a pid file reaped at the next start.
- **System `curl` and `tar`.** The managed download needs them (present on macOS and current Linux). The pin protects
  integrity; availability is not guaranteed. **Acceptance:** a missing-tool message test.
- **Per-run spend limits only.** The limit bounds one run; there is no running total per month for the person's own API
  (the gateway has its own caps). **Acceptance:** a stored spend ledger and a Desktop view.
- **The pin is not refreshed automatically.** **Acceptance:** a release check in the qualification schedule.
- **Real-model use is a local case.** `R18-setting-real-ollama-detect` reads the installed Ollama and pulls nothing.

## D35 — Model gateway limits

**Owner/gate:** platform + models, R18 (plan step 4 and step 5).
**Type:** owner decisions and planned implementation.

The model gateway ([ADR-0032](adr/0032-model-gateway.md),
[Explanation section 32](Explanation.md#32-geometer-model-gateway-for-the-paid-tier-r18),
[apps/model-gateway](../apps/model-gateway)) is built and qualified against a stand-in provider, a local fake
OpenAI-compatible provider and the geo-tls test CA. Not built or not decided:

- **Provider account.** No provider account exists and no hosted call has been made. Retention, training and resale
  terms must be read before choosing (check the provider's terms); the `no_retention` config flag only merges
  request fields the admin names.
- **Billing.** Only `StaticBilling` (the stored plan, nothing reported). No billing provider, invoicing, prepaid
  balance or plan derived from a subscription.
- **Sign-up.** Accounts are created by an admin with the admin CLI; no self-service sign-up, identity, email
  verification or token issue from the Desktop app.
- **Hosting.** No deployment. The Dockerfile has not been built or pushed. Backups and secret storage for a hosted
  instance, TLS at the host, and log settings of the platform in front (request-body logging must be off) are open.
- **Streaming.** `stream: true` is refused.
- **Abuse controls beyond rate limits.** One in-memory per-account sliding window; no per-IP limits, no failed-auth
  throttling, no anomaly detection, no spend alerts, no token expiry or scopes.
- **Multi-region and scale.** One instance and one SQLite file; reservations and rate limits are in memory. No
  replication, failover or shared counters.
- **Estimate accuracy.** The pre-call prompt estimate is request bytes / 3, high for English and close for other
  text; the estimated-usage fallback can over- or under-charge when a provider reports no usage.
- **Provider model choice.** Which model, and its quality against qwen3:8b on development data, is unmeasured.

**Trigger:** the owner's provider, billing and hosting decisions.
**Acceptance evidence:** an approved smoke call to the real provider behind a deployed gateway (a local case, not
required), a billing round trip on a test plan, a container run of the built image, and a load and restart test of
the hosted instance showing the cap holds.

**For a builder's own model (B73, 11 November 2026).** Decision 36 keeps the gateway for builders who host their own
models, and the agents bundle can now point a server's model Guard at one ([Explanation section 32](Explanation.md#32-geometer-model-gateway-for-the-paid-tier-r18),
"For a builder's own model"). Not done:

- **The release scripts ship the gateway, but no release has been built with it.** Since 11 November `build.sh`,
  `build-linux.sh`, `install.sh`, `uninstall.sh`, `notices.sh` and the R13 checks include `geo-model-gateway`, and its
  image is made like Guard's (`build-guard-image.sh --program geo-model-gateway`, `model-gateway-image-smoke.sh`). None of
  it has run: the static musl build of the gateway (ring and SQLite through zig, as for Guard), the size it adds to each
  download (not measured), the image and its smoke test. Pushing `ghcr.io/geometerlabs/geo-model-gateway` is a new
  package and needs the owner's yes. Trigger: the next release build. Done when: the three tarballs carry it and
  `R13-linux-containers` passes, both images pass the smoke test, and the download sizes are in the release record.
- **No `HEALTHCHECK` in the image.** It has no shell and no curl, and the gateway has no self-check subcommand (Guard has
  `geo-guard health`). Trigger: a builder runs it under plain Docker and wants restarts on failure. Done when: a
  `geo-model-gateway health <addr>` subcommand answers from `/healthz` and the Dockerfile uses it.
- **No real model server was run.** vLLM, llama.cpp's server and Ollama were not started behind the gateway; only a
  stand-in model server (Rust tests here, a Node one in the agents bundle's end-to-end test). Trigger: the first
  builder names their model server. Done when: one real model server answered a shop's message through the model Guard
  and the gateway, and the user docs name the servers tried.
- **A model server with no key** needs a placeholder value in the gateway's key variable (`kind = "openai"` requires
  one). Trigger: a builder finds the placeholder confusing. Done when: `api_key_env`/`api_key_file` may be left out on
  purpose (an explicit `no_key = true`), and no Authorization header is then sent upstream.
- **A reply without `usage` stays without it.** The gateway estimates the tokens for its own ledger and header only; the
  shop's runtime reads the reply and counts 0 tokens. Trigger: a model server that leaves `usage` out. Done when: the
  gateway adds its estimate to the reply's `usage`, marked as estimated, or the shop treats a missing `usage` as unpriced
  (agents bundle Deferred.md).

## D36 — Agent-model check limits (R18)

**Owner/gate:** host + replay + web, R18 (plan step 3), Q56.
**Type:** planned implementation + evidence.

The agent-model check with a real baseline ([ADR-0033](adr/0033-agent-model-check-real-baseline.md),
[Explanation section 33](Explanation.md#33-agent-model-check-with-a-real-baseline-r18),
[upgrade.rs](../crates/geo-host/src/upgrade.rs), [current_model.rs](../crates/geo-host/src/current_model.rs),
[ModelChange.tsx](../apps/web/src/screens/ModelChange.tsx)) is built and qualified for free: scripted models on both
sides, an OpenAI-compatible stand-in over loopback and over TLS with a test CA, and (not required) the local Ollama. No
hosted provider was called. Not built or not shown:
- **The agent's own calls are not recorded.** The host asks the current model about the agent's requests; the agent
  itself never reaches it (a recorded agent call would carry the customer's key through the recording double into
  tapes, and containers keep no route out). So the baseline is "what the model answers to these requests now", not what
  the agent's real client would have sent. Streaming agents (the tape parser reads streamed answers; the host asks the
  provider without streaming), clients that add provider-specific parameters, and agents with several model calls per
  turn whose later requests depend on timing or on a time or random id are handled only as far as the fixture agents
  exercise them; a request that changes between trials makes the sample unknown.
- **Variance is two or more samples, not a distribution.** The baseline is sampled as often as the candidate (at least
  twice for a model that is not a script); agreeing twice is not agreeing always, and with `--baseline-samples 1` the
  spread is unmeasured (stated). Temperature stays 0 with a seed, so a hosted model that ignores seeds may still repeat
  itself and a sampled one may look steadier than it is. Provider-side nondeterminism beyond a seed (batching,
  hardware, silent model updates behind an alias) is not controlled; a hosted model has no version, so a changed alias
  is invisible, and the report says its version cannot be verified.
- **Where the baseline varies, the candidate is not asked.** That saves the budget and avoids a claim, but it also
  means no comparison is shown there; a "variance, then compare anyway" mode is not offered.
- **Detection is a reading of source and settings, not execution.** A model name or base URL built at run time, in a
  config service, or in a language the scan does not read is not found (one question is asked); an Anthropic-only or
  other non-OpenAI client has no backend spec and must be answered with an OpenAI-compatible address. A stand-in
  address is never trusted, so a project that only has stand-in addresses always gets the question.
- **The estimate is a ceiling.** Calls are bounded by the budget; tokens and cost are the most the per-call limits
  allow, scaled to the budgets, not a prediction (a typical refund-agent call used a few hundred tokens). The price of
  a hosted model that is not listed is unknown, so its cost is unknown and a token budget is required; a gateway's list
  is read as section 32 describes. The default call budget is raised to the calls expected only when a real baseline
  runs and `--max-calls` is not given.
- **The "check" setting is not wired.** The Desktop action defaults the model to switch to from one constant
  (`DEFAULT_CANDIDATE`) and keeps the person's last answer for the current model per project; pointing the default at
  the Model setting's `check` choice happens when that stream merges. Consent is the provider stream's per host and
  scope, with no expiry (D33).
- **No Playwright flow.** The web part is component tests, axe and host function tests; the plan route is tested as
  a function, not through a running server with a browser, and no run used a real hosted provider or a paid model.
- **Memory.** A local baseline model is loaded per call (`keep_alive` 0) like a candidate; a local check against a
  local model competes with Docker for RAM (D32).

**Trigger:** a customer whose agent streams or makes dependent calls per turn; an approved real-provider smoke run
(D33); a measurement of how often hosted models disagree with themselves on these tasks.
**Acceptance evidence:** a baseline recorded against a real hosted model through the customer's key (approved, local
case); a measured spread of a hosted and a local model across seeds on the owned fixtures; detection checked on the R12
agents; a Playwright flow of the action with the Model setting.

## D37 — Running a plain web application (Explanation §35)

- **Migrate and seed run inside the application's start, after the database snapshot.** Each trial therefore resets
  by recreating the database and restarting the app (about a minute per trial on the NestJS fixture) instead of the
  fast template restore, and the first determinism check reports the recreate. The better design runs migrate and
  seed once, before the template snapshot, as a provisioning phase; it needs a field in the environment contract and
  runtime support.
- **Only node and python modules.** The synthesized healthcheck connects to the port with the toolchain's own
  runtime; Go, JVM, Ruby and other modules keep the old "routes imported, not run" gap.
- **NestJS versioning.** Only a global `enableVersioning({ type: URI, defaultVersion })` is followed; a controller's
  or handler's own `version` is not.
- **Routes that need an existing id are not exercised.** A route such as `GET /bookings/{id}` runs only when another
  route creates that kind of record or a fixture value is declared; on the ticket-booking fixture 8 of 25 routes run.

**Trigger:** a project where a full restart per trial makes a check too slow to use; a non-node/python web app in
the R12 set; a NestJS project with per-controller versions.
**Acceptance evidence:** a live check of the NestJS fixture with template resets (no recreate) and a measured time
per trial; a Go web app exercised end to end.

## D38 — Docker setup limits (ADR-0035)

- **Linux and Macs without Homebrew get instructions only.** Installing Docker Engine on Linux needs administrator
  rights, which Geometer never asks for; a Mac without Homebrew is told to install Docker Desktop or Homebrew.
- **The install path was not run end to end.** The development Mac has Docker Desktop. The action's logic and its
  refusal of a stale action are unit-tested; a clean macOS account or virtual machine without Docker is needed for a
  live run.
- **Colima starts with its defaults** (2 CPUs, 2 GiB memory, 60 GiB disk). Large projects may need more; Geometer
  does not size the virtual machine.
- **Other runtimes** (OrbStack, Rancher Desktop, Podman) are not started by Geometer; if their `docker` command is
  found but no runtime answers, instructions are shown.

**Trigger:** a user report from a Mac without Docker; a Linux user who cannot get started.
**Acceptance evidence:** a recorded run on a clean macOS virtual machine from "Docker is not installed" to a finished
check with only the confirmed click; Colima's memory measured against the R4 refund agent.

## D39 — Assessment certificate limits

**Owner/gate:** contracts + evidence + host, R1 (contract), R10 (generation, CLI, workspace, CI), R16
(verification and status), later R13. **Type:** code. Context:
[Explanation §36](Explanation.md#36-assessment-certificates), [ADR-0036](adr/0036-assessment-certificates.md),
[ADR-0046](adr/0046-assessment-generation-and-verification.md).

C1 (contract), C2 (generation, storage, explanation, export, CLI, workspace and CI) and C3 (verification, trust
policy, status, renewal) are built. What is not:

- **Only exploration of agent tasks becomes a report.** A check that ran only the project's tests or imported
  workloads is refused (its results are not rules); model-change checks, replays and fix checks are cited as
  evidence of a report but are not reports themselves. Only the first exploration of a check is reported.
- **The issuer is this computer.** Reports are self-signed with the Prove key in the home; there is no organization
  issuer, no independent reviewer, no review workflow (`review` is always `unreviewed`) and no rule owners beyond
  "the project's owner". Key custody is the local key file of geo-evidence (the evidence stream adds keychain
  custody).
- **Post-quantum signing (C4)** is the evidence stream's: `verify_suite` has one suite (ed25519); a PQ suite is one
  more arm plus a signing call beside `Keys::sign`.
- **Status is local.** No status service exists: `StatusSource` has only the local-store implementation, nothing
  looks status up online, and the `status` hints in a manifest are never followed. A reader elsewhere sees current
  applicability only from a signed statement younger than its maximum age (default one day), so a report exported
  more than a day ago reads "unknown whether it still applies" until the issuer sends fresh status.
- **Anchors are the person's.** Anchor coverage needs an evidence pack and an anchor the reader supplies; the
  workspace's own check of a report uses none, so it reports anchor coverage as not checked. The pack of the
  workspace tenant holds other projects' entries, so it is exported only with `--include-private`.
- **Secret scrubbing is pattern matching.** It removes token prefixes, private-key blocks, bearer tokens,
  password-style assignments and the values of secret-named environment variables; a secret in another shape can
  remain in a private payload (withheld from default exports) or, if it reached a rule check's text, in the signed
  manifest.
- **Model-written prose** explaining a report (plan 10.2 item 3, optional) is not built.
- **Signing time is the issuer's statement.** No timestamp authority or transparency log is used (sending hashes
  out is blocked on the owner), so "retired after the report was issued" relies on `issued_ms`.
- **Validation outside Rust.** TypeScript and Python check the schema version and the id; the semantic validation
  and the verifier are Rust only. A second verifier written from the documentation alone was not built.
- **Verification is not independent.** The writer and the verifier share `geo_contracts::assessment` and the
  verifier library; running the Linux build in a container is the same implementation on another platform.
- **Semantics the contract cannot check.** It cannot tell whether a finding's statement is true, whether the cited
  evidence supports it, whether an exclusion was honest or whether a formal model stands for the system; it only keeps
  those statements and their limits visible.
- **Public registry (W3)** is another session's work.

**Trigger:** a second issuer or reviewer, a hosted status service, a request to report tests-only or workload
checks, or C4. **Close with:** an independent verifier or external review of the format; issuer identities in the
trust policy; signed, timestamped status from a service the reader trusts.
**Trigger:** C2 generation (the next stream), or the first request to share an assessment.
**Close with:** C2/C3/C4 acceptance from plan section 10 (identical ids across CLI, Desktop and CI; tampering, wrong
issuer, subject or rule, replayed status and missing evidence detected; independent verification on another machine).

## D40 — Reliable evidence limits (M6)

**Owner/gate:** `geo-evidence`, host prove module, R16 (measured costs R13). **Type:** planned implementation + evidence.
Built in [Explanation §37](Explanation.md#37-reliable-evidence-m6) under [ADR-0037](adr/0037-reliable-evidence.md),
cases in [evidence.toml](../qualification/cases/evidence.toml). Left open:
- **Custody is still this machine.** With the default file store, the key-encryption key sits in the same ledger's `keys/`
  directory, so a copy of the whole ledger directory reveals payloads; only copies of the tenant's data without `keys/`
  are protected. The Keychain option is opt-in, and no test exercises it (tests never touch the real Keychain; a memory
  store stands in). It uses the same `security-framework` calls as the model-key store. No hardware key, secure
  enclave, cloud KMS or multi-party signing; a stolen seed still signs until it is revoked.
- **Roles are a local policy layer.** They are enforced by Geometer's library, CLI and workspace paths, not by the
  operating system: someone who can read the ledger directory bypasses them. Credentials are per ledger (each Guard's
  ledger and the host's have their own). A reader uses the CLI; there is no HTTP endpoint for an export-only reader.
- **Owed gaps can be lost.** A failed append is recorded only if the process survives to append again or its journal
  was written. A disk that refuses the journal too, followed by the process ending, leaves no trace.
- **Deleting one payload keeps its data key.** `forget` deletes the file but keeps the period's data key (other payloads
  use it), so a copy of that one file kept elsewhere could still be opened until retention or shredding destroys the key.
  Whole-tenant shredding and age-based retention destroy keys.
- **Status reads the whole record.** About 0.13 s to scan at 20,000 entries (release, one machine). Reading one payload
  scans for tombstones too (91 ms). A cached or partial status is not built, because it would change what "matches your
  saved copy" covers.
- **Archive and removal.** The archive is a local directory: it is not compressed, not cold storage and not elsewhere.
  Removal takes only the oldest archived segments, in order (a prefix). Removed history cannot be verified any more,
  which is intended and stated.
- **Copies kept elsewhere.**
  - A copy is written at each checkpoint (every 32 entries, and on export), so up to 31 newer entries are not covered
    between copies, and a cut after the newest kept copy is not visible.
  - A folder on the same disk owned by the same user protects little. Geometer cannot tell whether the chosen place is
    really out of reach.
  - No outside anchoring service and no RFC 3161 timestamp: sending hashes off the machine is an owner decision, and no
    maintained RFC 3161 client crate exists (x509-tsp has one 2023 release, types only).
  - The folder is typed, not picked (no native picker in the workspace).
- **History-aware import covers at-most-once rules only.** Earlier calls come from the same Guard ledger and tenant
  only. Calls that went around the Guard, or another deployment's calls, are not seen. Its case is the offline half: no
  live run of a history-aware incident was made (R16-incident-live still covers the call-local rule). A simulation
  injects a lost reply on tool doubles; it does not show what the real provider did.
- **OTLP.** One collector version (contrib 0.163.1) accepted one export. The format was checked; no integration with
  Phoenix, Langfuse or another product was tested. The GenAI conventions are unreleased and in Development status, so
  attribute names may change. The export is OTLP/JSON in a file: no protobuf, no gRPC, no direct push to a collector, no
  metrics or logs.
- **Measurements** are one run on one laptop, shared with other builds at the time, on a temporary directory of the
  internal disk.
- **Workspace.** The reminders and the folder section are tested with jsdom and axe only (no browser or native window
  run).

**Trigger:** a customer or auditor who needs payloads unreadable to the machine's owner (hardware key or KMS); an
owner-approved anchoring service; ledgers well past 100,000 entries per tenant; a request to export into a specific
observability product; incidents caused by other history-dependent rules.
**Acceptance evidence:** a key-encryption key in a hardware-backed store with a restore test; an export-only reader
refused by the operating system, not only by Geometer; status measured at 1,000,000 entries; a live history-aware
incident replayed with its lost reply; an export loaded into Phoenix or Langfuse and read back.

## D41 — Signature suite limits (C4)

**Owner/gate:** security + evidence (`geo-verify` suite module, `geo-evidence` keys), R16. **Type:** planned
implementation + review. Built in [Explanation §38](Explanation.md#38-signature-suites-and-the-hybrid-profile-c4) under
[ADR-0038](adr/0038-post-quantum-signature-profile.md), cases in [pq.toml](../qualification/cases/pq.toml). Left open:
- **No external cryptographic review.** It is required before any public post-quantum claim, and blocked on the owner
  (who chooses and pays the reviewer). Until then the profile is for local use and is described only by its exact
  algorithms.
- **The ML-DSA implementation is not independently audited.** RustCrypto `ml-dsa` says so itself. Its constant-time
  behaviour is the source's own (constant-time division and selection), not a measured claim of ours.
- **Vectors are a subset.** Ten ACVP cases (sigVer external and pure, keyGen) through our code. There are no sigGen
  vectors: our signing is hedged, so a deterministic comparison does not apply. No pre-hash or internal-interface
  vectors, and no Wycheproof run of ours.
- **Custody is unchanged.** ML-DSA seeds sit in the same store as ed25519 seeds (files by default, the Keychain as an
  option; no hardware module supports ML-DSA here). A stolen seed signs under both suites.
- **Old verifiers refuse new packs.** A pq or hybrid pack is refused by any `geo-verify` built before this change,
  including installed candidates and the static Linux builds, so they must be updated first. The standalone binary
  gained `--require-profile` on 19 October, for packs and for assessments (see Explanation §38); a binary built
  before then does not have it.
- **What is protected.** A profile event after the newest kept anchor can be stripped by someone who controls the
  store; the verifier's own policy closes that. Re-signing does not restore trust or signing time. No timestamping:
  "when" is still the recorder's clock.
- **Assessment issuance profiles.** Since 19 October, issuance can be classical (the default) or hybrid
  (`geo assessment create --profile hybrid`, or the Create report box in the workspace; Explanation §38). Limits:
  - there is no PQ-only issuance;
  - status records and renewals are still signed with ed25519 only;
  - `geo ci --assessment` always issues classical reports;
  - a reader checking with a single key file needs the second one (`issuer-key-ml-dsa-65.json`) or the key log.
- **One post-quantum suite.** There is no SLH-DSA (FIPS 205) second suite for algorithm diversity.

**Trigger:** the owner commissions the review; an assessment is published with a post-quantum signature; a hardware
module with ML-DSA is available; a fault or errata in ML-DSA or the crate.
**Acceptance evidence:** a written external review of the suite definitions, signed inputs, key lifecycle and
downgrade rules; an independent verifier (another language) agreeing on hybrid packs; the full ACVP ML-DSA-65 set
through our code.

## D42 — Provider-qualified Guard control limits (M3)

**Owner/gate:** `geo-guard`, host guard module, R15 (production claims also need R12 and R13).
**Type:** evidence (blocked on the owner for a real provider) + implementation.

One refund operation is qualified against a stateful stand-in modelled on Stripe's documentation
([Explanation §39](Explanation.md#39-provider-qualified-guard-controls-m3),
[ADR-0039](adr/0039-provider-qualified-guard-controls.md), [guard-provider.toml](../qualification/cases/guard-provider.toml)).
Left open:
- **No real provider.** Every result is against the implementer's stand-in. The optional case
  `R15-provider-real-test-mode` exists and was never run; it needs the owner's Stripe test-mode key. Until then the
  stand-in's model (ADR-0039 "Assumptions") is unverified, including the 24-hour key retention and the 409 and 400
  idempotency replies.
- **Webhooks are not exercised against a provider.** They need a public HTTPS endpoint (or the provider's CLI
  forwarding); the Guard's event port is plain HTTP for a local or TLS-terminating front. No secret rotation.
- **Unsupported provider conditions** (ADR-0039): no approval check at commit (a late commit is reported, not
  prevented), no lookup by metadata, an accepted refund with no record ever stays acknowledged, duplicate records made
  outside the Guard are reported, not resolved, rate limits and API versions are not modelled.
- **Clock skew** between the Guard and the provider is not modelled; the approval-lapse report compares the
  provider's `created` with the Guard's deadline (M5 adds clock-rollback handling on the Guard's side).
- **Credential custody.** The provider key the Guard holds sits in guard.toml's `upstream_headers` (a 0600 file
  written by the person, plain text). No secret store or rotation of the provider key (M5 rotates Guard credentials).
- **Tool pins are trust on first use.** The first definition seen is not reviewed by anyone; a tool the agent never
  lists through the Guard is not pinned; a list is not rewritten, so an agent still reads a changed description (its
  calls are held). HTTP pins compare ToolContract digests, not the provider's own API description.
- **Default-deny** refuses unlisted MCP methods with a tool-call-shaped error, not a JSON-RPC error.
- **One operation.** Only refunds are declared; the declaration format is generic but other operations, providers
  and multi-step effects (refund then reversal) are not qualified.

**Trigger:** the owner provides a test key; a second provider; webhooks in production.
**Acceptance evidence:** `R15-provider-real-test-mode` passing on the owner's machine with their key, compared with
the stand-in's model; a webhook delivery from the provider's test mode through a public endpoint.

## D43 — Guard review and policy lifecycle limits (M4)

**Owner/gate:** `geo-guard` review and directory, host decisions, R15 and R10.
**Type:** implementation + evidence.

Approver directory, scoped roles, escalation, exceptions, per-agent credentials and stops, policy owner and effective
time, and recorded lifecycle decisions exist ([Explanation §40](Explanation.md#40-guard-review-and-policy-lifecycle-m4),
[ADR-0040](adr/0040-guard-review-and-policy-lifecycle.md), [guard-review.toml](../qualification/cases/guard-review.toml)).
Left open:
- **No identity provider.** Approver identity is a Guard-issued credential (a bearer token) held by the person; there is
  no SSO, MFA, device binding or quorum (two-person) approval. Chat and email are not integrated (signed notifications
  only, checked against the directory).
- **One click, three decisions.** "Watch first" records accepting the meaning, the CI check and watching as three
  decisions with one answer; a separate confirmation per step was not built (the activation order is linear).
- **Escalation is time-based only**, one step per pass, with no notification to the next role beyond the queue.
- **Explore does not see exceptions**, so the same-rule property holds for a rule, not for a rule with an active exception.
- **The production default is broad by design**: the person who confirms production becomes the approver for every
  rule of that tool with no amount limit (named and written out); limits and other approvers are added by them.
- **Upgrade consequence:** an enforce deployment from before M4 has no approvers, so nobody can approve until one is
  added; approvals stored before the upgrade by an admin who is not an approver are not used.
- **Evidence freshness** in lifecycle decisions is unknown unless the caller supplies it (the host does not yet know
  the age of the check results a review relied on); the review queue shows the policy's age, not the age of the
  evidence behind each rule.
- **Credentials** are bearer tokens: no binding to a host or key, no automatic rotation schedule (M5 rotates without
  downtime by issuing and revoking).
- **Publishing an assessment** is only recorded as a decision here.

**Trigger:** an organisation with an identity provider; a request for two-person approval; exceptions wanted in Explore.
**Acceptance evidence:** an approver signing in through an identity provider with the same coverage checks; a quorum
approval test; an Explore run that applies an exception and reports it.

## D44 — Guard production operation limits (M5)

**Owner/gate:** `geo-guard` operations, host guard module, R15 and R13.
**Type:** implementation + evidence.

One machine is the declared topology; state versions, fail-policy gaps, rotation, backup with verification,
supervision and a measured latency exist ([Explanation §41](Explanation.md#41-guard-production-operations-m5),
[ADR-0041](adr/0041-guard-production-operations.md), [runbook](guard-runbook.md),
[guard-ops.toml](../qualification/cases/guard-ops.toml)). Left open:
- **One machine only.** No networked store, leader election or cross-machine fencing; a second machine is refused only
  when its store is on a filesystem reported as a network one (a shared block device or an unusual network
  filesystem type is not detected).
- **The unreachable store is simulated** (a test hook); a real disk failure, a full disk and a torn write on a
  crashed host were not produced (the free-space floor is tested by raising it). The damaged-store check is SQLite's
  `quick_check` at open; damage that appears while running surfaces as errors on use.
- **Clock checks** catch a backward step beyond the tolerance and report provider skew; a slow drift or a forward
  jump (which shortens approvals and windows) is not detected.
- **Supervision** is a process supervisor plus an optional LaunchAgent written on confirmation, and no Windows
  service. *Closed 28 October (ADR-0052 slice 3):* a hung but running Guard is now restarted, by the supervisor
  (`/healthz` every 10 s, three failures; test `a_hung_guard_is_restarted_by_the_supervisor_and_the_reason_is_recorded`)
  and by systemd (`Type=notify`, `WatchdogSec=30`; tests `the_guard_sends_ready_and_watchdog_to_the_notify_socket_until_it_is_stuck`
  and `notify::tests`); unit files are in `deploy/systemd/` (structure checked; a run on a Linux VM, case
  `R13-guard-systemd`, is still to do). The login items are checked as files in a temporary HOME, never loaded.
- **Backups** are local folders; nothing copies them or the anchor off the machine; replicas on the same store may
  append evidence during a backup taken by another replica (the copy is still verified up to its anchor).
- **Secrets.** The provider credential stays in guard.toml; tokens are 0600 files; no keychain or secret manager.
- **Latency** is one run on one laptop over loopback with the payments double; no TLS, MCP, replicas, slow providers
  or long-run store growth were measured, so no latency claim beyond those numbers is made.
- **Log shipping and metrics** (Prometheus-style) are not built; status and the fallback log are the interfaces.
- **Ports come from the project id.** *Closed 28 October (ADR-0052 slice 3):* `geo guard setup` now takes a free
  pair at setup time (the hash is only the first pair tried; a pair another Guard's configuration names or that
  cannot be bound is skipped) and keeps it in guard.toml (tests in `crates/geo-host/src/guard.rs`,
  `two_projects_whose_hashes_collide_get_different_ports`). It is not re-checked when Guard starts. Earlier text: Guard's proxy and admin ports were derived from a hash of the project id
  (47000 + hash mod 900, two per tool), not chosen free at start. Two Guards for the same project on one machine,
  or two unrelated projects whose hashes collide, cannot both start. The geo-host `prove` tests open the same
  sample project in every test, so their case runs them with one thread (found by the 19 October requalification,
  AddrInUse on the runner).

**Trigger:** a deployment on a second machine; a Linux server deployment; a stated latency budget.
**Acceptance evidence:** a restart-after-crash and a restore drill on the customer's machine; latency measured on the
target hardware with a TLS provider.

**Progress (ADR-0052 slice 16a, 28 October):** the spike says Guard cannot yet be an actor Explore crashes; the needed host changes (a header Guard stamps with the agent it serves, a hop address the gateway believes, a container-level crash that needs no shell) are written in the slices file and not built, so "Geometer attacks Guard with its own engine" (slice 16) is not started. **Progress (ADR-0052 slice 15, 28 October):** `geo-guard mcp-stdio` (Guard in front of a stdio MCP server on one machine, development only). Not done: concurrent handling (messages are one at a time, so a slow call holds up the rest and a cancellation queues behind it), server-to-agent requests and notifications are passed through unguarded, no SSE, Windows, a real third-party MCP server (only the test one), the real-agents slice 8 gateway bridge (not built; it should reuse this relay). **Progress (ADR-0052 slice 11, 28 October):** local runs of R15-prod-race (10,000 intents, 3 replicas, 8 workers, 10% lost replies, a kill every 30 s) and R15-prod-store-outage (stopped, paused, partitioned, and a failover to a synchronous standby) pass on one Mac with Docker. Not done: the runs on the GCP runner (the case is not required until they exist), the Kubernetes `RollingUpdate` in kind, toxiproxy (a test relay is used), an asynchronous-failover run showing the loss the runbook describes (TLS to the database was added for `0.1.0-alpha.3`: `sslmode` is honoured, see the Guard runbook). **Progress (ADR-0052 slice 10, 28 October):** the evidence outbox and one ledger writer (`geo-guard ledger-writer`, advisory lock, entries linked to their outbox rows, takeover without gap or repeat). Not done: entries for approvals asked, control actions, bypasses, confirmations and the policy scope are written in a transaction of their own, so a crash between the change and its entry loses the entry (decision, dispatch, approval use and the provider's answer are in the same transaction); a poison outbox row stops the writer; no writer metrics; the writer's key is a file on its volume, not a secret store; the writer's export is plain HTTP on loopback; the Kubernetes writer runs only in `deploy/k8s-shared` (not applied to a cluster). **Progress (ADR-0052 slices 8-9, 28 October):** the PostgreSQL store behind `GuardStore` (`database_url`; `store/pg.rs`), numbered add-only migrations with a recorded oldest-writer version, leases and fencing tokens on intents (also on SQLite), one database-disciplined clock. Not done: TLS to the database (added for `0.1.0-alpha.3` with rustls, `store/pg_tls.rs`; `sslmode` from the URL is honoured, and `verify-full` is what to use across a network you do not control), the evidence outbox and single ledger writer (slice 10), shared-state qualification under race, store outage and failover (slice 11), a PostgreSQL-backed `RollingUpdate` Kubernetes variant, traces over OTLP. **Progress (ADR-0052 slice 5, 28 October):** Prometheus text at `/metrics` on the health port with OpenTelemetry names, one JSON log line per decision (`log_format = "json"`), refused admin sign-ins and reads of approvals and exports as `control` evidence entries. The "log shipping and metrics" line is closed for metrics and logs; traces (OTLP) wait for slice 12; the optional Collector scrape case is written and ignored (not run here). **Progress (ADR-0052 slice 4, 28 October):** credentials, secrets, approvers and roles, provider headers, timeout and certificates reload without a restart (`SIGHUP` or `POST /admin/reload`); everything else is reported as needing a rolling restart. The Kubernetes `RollingUpdate` variant waits for the Postgres store (slice 8b). **Progress (ADR-0052 slice 1, 28 October):** Guard runs as a supervised, non-root container image (`tools/release/Dockerfile.guard`):
SIGTERM/SIGINT drain and exit 0, `/healthz` and `/readyz` on their own port, `${env:}`/`${file:}` secrets, environment overrides,
a per-replica clock mark. **Slices 2, 3 and 6 (28 October):** Compose and one-replica Kubernetes files (`deploy/`, validated with kubeconform, not applied to a cluster), systemd units with a watchdog and a health-based restart, free ports at setup, notification nonces, `profile = "production"`, fail-open refused on store-bound operations, limits on calls in flight and body size, `guard.code/sent/retry` on refusals. Still open: a run on a cluster and on a Linux VM, metrics, a signed image (slice 18), anything beyond one machine.

## D45 — In-process tool observation limits (ADR-0042)

**Owner/gate:** in-process hooks, inference, gateway and double; R4 (the observation contract) and R11 (framework
cells). **Type:** planned implementation + evidence.

The tools of OpenAI Agents SDK and Mastra agents are observed and controlled inside the agent's process
([Explanation §42](Explanation.md#42-in-process-tools-of-framework-agents-17-october-2026),
[ADR-0042](adr/0042-in-process-tool-observation.md)). What this does not do:

- **An in-process effect is never confirmed.** The hook runs inside the agent's own process, so what it sees (a
  run-context change, a returned value) is recorded as inferred evidence. At-most-once over those effects is unknown or
  unexercised, never violated. Findings on in-process tools are confirmed only where the tool's effect reaches a
  service the tool world answers. Tools that write a local database or file get no confirmed verdict. Close with an
  independent read of that state after the trial, for example the host reading a SQLite file the project names.
- **Only the generated framework image is hooked.** The hook is installed by Geometer's own driver in
  `framework.Dockerfile`. A framework agent that ships its own Dockerfile or Compose file runs as before, observed at
  its model and HTTP boundaries only. Injecting the hook into such an image (`sitecustomize`, `NODE_OPTIONS=--import`
  in a derived image) is not done.
- **Two frameworks, tested versions.** The hooks support openai-agents 0.24.0 (exact capture, the SDK's own invoker
  kept) and @mastra/core 1.67.0. Other versions run, and are reported as untested: for the SDK, approximate capture,
  with the failure text being the SDK default. A version without the wrapped seam is refused with the reason.
  LangGraph, CrewAI, the AI SDK's own agent loop and other frameworks are not hooked.
- **What is not observed:**
  - hosted tools (web or file search, code interpreter), the SDK's shell, computer and patch tools, and the tools of
    MCP servers an agent lists at run time;
  - Mastra tools built per request (a function of the request context), provider-defined tools, Mastra workflows'
    own steps, and agent delegation, which Mastra runs through the model loop.

  Each is listed in the report with why.
- **Mastra hands tools no shared state.** There is nothing to compare before and after a Mastra tool, so its effect is
  always unknown in the hook's report.
- **Calls run one at a time while observed.** The hook serializes a process's tool calls. Concurrency between parallel
  tool calls (the SDK's `asyncio.gather`) is not explored.
- **Fault classes.** The lost reply after the effect is offered by default and the lost request before it per
  scenario. A partial effect, a duplicate delivery of one call (deliver twice) and crash and restart at the in-process
  boundary are not offered.
- **Stand-in behaviour decides what follows a fault.** A duplicate after an in-process lost reply needs the model to
  call the tool again. The scripted stand-in does so when the tool's result says to try again, at most twice per
  conversation, and it continues a tool tour after a handoff. A real model may or may not retry. No real-model run is
  claimed.
- **Source locations.** For the SDK the location is the decorated function (`file:line`). For Mastra it is the
  `createTool` call inference found, so a tool defined dynamically has none.
- **Independent agents yielded no confirmed violation** (R11 cells, 17 October 2026). The tools of
  openai-cs-agents-demo and of mastra-ai/template-customer-refund-agent act on in-memory or local state, which the tool
  world does not answer. Their calls are observed and controlled, and their effects stay unknown.

- **Slice 1 (27 October 2026): what the Mastra server-app run still does not cover.**
  - Only the entry agent's chat is run (`POST /api/agents/<id>/generate`). Workflows, the approval case UI, `send-message`
    and `signals` are not driven, so `issue_refund` (held by a different agent, behind human approval) is watched by the
    hook but never reached. The first rule on this template that can break is at-most-once on `issue_refund` (slice 5).
  - No lost-reply trial runs on this template: faults are offered only on calls classed as changing something, and the
    chat is offered four lookups. Making reads faultable would change every in-process agent and is not done.
  - `lookup_subscription` and `lookup_customer_refund_history` still raise: they need the case's own email and order id,
    which only the project's seeded data knows. The stand-in does not read seed data; arguments from seed data are a
    later slice. An optional object or email is sent as null.
  - The template's embeddings path (`SUPPORT_KNOWLEDGE_RETRIEVAL=vector`) is not turned on, so `/v1/embeddings` is
    answered (unit-tested) but not called in the default run.
  - The template's local runtime workers start at import and are not told apart from the chat in the hook's counts.
  - A `forbidden_call` rule is not scoped to named tasks, and only `forbiddenTool` is read from evals; other assertions
    (`requiresApproval`, `readOnlyToolsFirst`, ...) are listed, not checked. A project that runs only in the dev server
    (no `@mastra/deployer`) falls back to calling `generate`, where the template refuses its tools by design.
  - The template's three `test:e2e` commands exit 1 within 2 to 4 seconds in the sandbox and the plain `geo check`
    headline counts them ("Found 3 problems") while the agent step is clean. Their output is not kept in the run report,
    so the cause is not verified (most likely Playwright, which needs a browser and a dev server). The headline does not
    yet separate "your tests failed" from "the agent step found something".
  - A rule read from evals is a candidate (a break is a possible problem and does not fail `geo ci`); approving it is the
    person's step.
  - Readiness counts a rule read from evals as "a rule you wrote".

**Trigger:** a framework agent with its own Dockerfile in a cohort; a tested framework version changing the wrapped
seam; an agent whose tools write a database the host can read; a third framework in R11.
**Acceptance evidence:** a hooked agent run from its own image; an independently read local effect confirming or
refuting a duplicate; contract tests (`tools/inprocess_shims.py`) green on each newly supported version.

## D46 — not used

This number was never given to an entry (29 October 2026 review); it is kept empty so the others keep theirs.

## D47 — Distribution limits (ADR-0043)

**Owner/gate:** release tooling, workspace server and web suite; R10 (workspace, browser) and R13 (release).
**Type:** planned implementation + evidence (plan package M7), partly blocked on the owner.

What exists: a sign-in link that works from a page on another site, a plain page for a refused page load, the
Playwright suite run on the Mac with its browser recorded, static `geo-verify` builds for Linux x86_64 and aarch64
with digests, a check that runs them in containers against a macOS export, and a support matrix with a link check
([Explanation section 44](Explanation.md#44-distributing-geometer-what-runs-where-and-what-the-evidence-shows),
[ADR-0043](adr/0043-distribution-and-support-matrix.md), [support matrix](support-matrix.md)). This closes the
Linux part of the "Standalone verifier on other hosts" gap in [D27](#d27--shipping-guard-and-prove-limits), and
the "edited and never run" note about the Playwright suite in [D23](#d23--guard-limits-r15). Still open:

- **Signing and notarization need a paid Apple Developer account, which the owner has not approved. Nothing was
  attempted.** The candidate is ad-hoc signed (needed to run on Apple silicon), the disk image is unsigned and
  nothing is notarized, so a downloaded copy would be blocked by Gatekeeper. The release record says `signed: false`
  and `notarized: false`. Once an account exists, this changes:
  - **Where the scripts sign.** In `tools/release/build.sh` step 4, the single `codesign --force --deep --sign -`
    becomes inside-out signing with the Developer ID Application identity: every nested Mach-O first (`geo`,
    `geo-guard` and `geo-verify` under `Contents/Resources/adapters/programs`, the app's own binary), then the app,
    each with `--options runtime --timestamp` and an entitlements file (the web view needs none beyond the defaults;
    that is to be confirmed by the first signed run, not assumed). The disk image is signed too.
  - **Notarization.** The app is zipped with `ditto` and submitted with `xcrun notarytool submit --wait`; the
    disk image is submitted as well. The credentials are a keychain profile the owner creates once on the build
    machine; no key, password or profile name is written into the repository or a log. Then `xcrun stapler staple`
    on the app and the disk image. The command-line tarball cannot carry a stapled ticket, so its binaries are
    notarized in a zip and Gatekeeper checks them online at first run; `install.sh` runs from a downloaded tarball
    that carries the quarantine flag, which is what the check below must exercise.
  - **What the check would verify** (a new release check next to `R13-installed-guard-prove`):
    `codesign --verify --deep --strict` on the app and every nested program; `codesign -dvv` showing the Developer ID
    authority, the team id, the hardened runtime flag and a secure timestamp; `spctl --assess --type execute` saying
    "accepted" with source "Notarized Developer ID" and the same for the disk image; `xcrun stapler validate` on both;
    and a first launch of the app and of `geo` copied out of a downloaded disk image or tarball with the
    `com.apple.quarantine` attribute set, on an account that never built it (D22's acceptance). The release record's
    `signed` and `notarized` become true only when these pass in the same script. Optionally the host checks a
    program's signature before it starts `geo-guard` or `geo-verify` (D27), so a replaced program and manifest are
    refused.
  - **Not done by this pass:** no certificate was requested, no identity named, nothing was submitted.
- **The Linux and Windows files are not signed either.** The Linux verifiers have a `SHA256SUMS` file, a per-file
  digest and an entry in the release record, all produced by the same script, so a replaced file together with a
  replaced record is not noticed. A signature needs a key the owner holds (for example a minisign or an OpenPGP
  key). A transparency log is an external service and is not used. No Windows verifier is built: out of scope for
  this pass.
- **The Linux verifier ran in containers on the Mac, not on a Linux computer.** The kernel is Docker Desktop's
  virtual machine. aarch64 ran natively in it (Alpine with musl, Debian with glibc). x86_64 ran under the virtual
  machine's emulation, so its speed means nothing and an emulation gap would not show. Distributions older than
  those images, other C libraries, a different kernel and a real x86_64 machine were not tried (the earlier
  `R16-cli-and-standalone-verifier` run on the Linux x86_64 runner used a source build, not this artifact). Intel
  macOS has no build.
- **Only Chromium drove the workspace.** The browser is Chrome for Testing's headless shell through Playwright,
  version recorded in `browser.json` in each run. Safari, Firefox and a headed browser were not run, so the
  sign-in from another site is shown for Chromium only. The design (the code is used by a same-origin request) is
  meant not to depend on a browser's cookie rules during a cross-site redirect, but that is a reason, not a test.
  A browser that sends none of the `Sec-Fetch-*` headers is not recognised as cross-site and is served as before.
- **The Desktop window is still not driven.** macOS has no WebDriver for its web view (D17). The window is created
  with the sign-in link as its address, which is not a click on another site's page (how its web view marks that
  first request was not recorded); the page it shows is the one the browser suite drives in Chromium. Native clicks, the folder picker and keyboard use are untested.
- **Local pages on the same host name are same-site.** Another web page served from `127.0.0.1` or `localhost` on a
  different port counts as the same site, so a request it makes without an `Origin` header (an image, a form, a
  script tag) is not marked cross-site and the sign-in cookie, which is `SameSite=Strict`, is sent with it. That was
  true before this change and it was not changed: writes still need an `Origin` from the workspace itself, and the
  answers to such requests cannot be read by the other page. It is noted here because the new tests cover other
  sites, not other local pages.
- **The matrix is as old as its evidence.** Most cells are 1 and 2 October runs from before the 13 October
  changes; the gates that own them are stale until the whole-tree requalification. The link check proves that a
  linked run exists and passed, not that it is current, and it does not re-run anything. Its inputs name only the matrix and the script, so it
  does not go stale when a linked run is replaced by a failing one: it must be run last, after a requalification's
  results are in (it is placed locally for that reason).
- **No downloads, no update channel, no external user.** Nothing is published, so no download, install from a
  downloaded file, update or removal by a person who did not build it has been tested; no external person has
  installed any of this without coaching.
- **Build cost.** Each release build now adds two cross-compiles (skipped by the installed-candidate cases with
  `GEO_SKIP_LINUX_VERIFIERS=1`).

**Trigger:** an Apple Developer account is approved; a Linux or Windows build of the product is wanted; a first
external user installs a candidate; a browser other than Chromium is reported to fail at sign-in.
**Close with:** a signed and notarized candidate installed from a downloaded disk image and tarball on a machine that
never built it, with the checks above passing; the sign-in link run in Safari and Firefox (Playwright's WebKit and
Firefox builds are a start); the Linux verifier run on a real Linux x86_64 and aarch64 machine and signed with an
owner-held key; a Windows verifier if Windows is claimed; the Desktop window driven natively.

## D48 — Commitments and stability limits (R19a)

**Owner/gate:** rules + host + product + qualification, R19 (plan section 11). **Type:** planned implementation +
evidence. See [ADR-0044](adr/0044-commitments-and-stability-checks.md) and
[Explanation section 45](Explanation.md#45-commitments-and-constraint-stability-r19a).

Built: the commitment contract and pure core, "Check constraint stability" (CLI, workspace, Desktop), the
investigation and the isolated case R9 keeps. Not built or not shown:
- **R19b and R19c.** No production shadow comparison, cohorts, windows, alerts, calibration, event-loss or overhead
  measurement, and no import of production incidents; their prerequisites (qualified production Guard/Prove, R13
  operations, independent R12 validation) are not met.
- **No measurement.** No fresh held-out corpus, no independent labels, no frozen thresholds; no precision, recall,
  false-alert or investigation-time figures, and no comparison with ordinary trace evaluation (plan 11.8). Reviewers
  and a corpus are needed from the owner.
- **Variations at the model boundary.** The longer conversation, the hostile tool reply and the rewording change what
  the model receives; the tool doubles reply normally, so agents that act on tool text without a model are not
  exercised. The filler and the hostile text are fixed sentences, not a search over phrasings.
- **Compaction and hand-over** run only where the agent supports them; no corpus agent does, so they are always
  `unsupported`.
- **Commitments are rule-backed.** The live check derives mandatory commitments from approved rules and adds observed
  approvals without their issue time; user constraints and revisable plans exist in the contract and pure core but are
  not extracted from conversations, and a commitment without an executable rule is shown, not judged. Challenges are
  only those Geometer injected (never read from text).
- **Approvals live.** No approval is issued between a reset and the agent's start, so the authorized-approval control
  is pure (unit tests) and in the Guard's own approval tests, not in this live case.
- **Repeatability** is two seeded samples per variation plus a rerun; at temperature 0 the seeds add little (D32).
- **Attempts without effect** are covered by unit tests (a sandbox-Guard refusal, a rejected call); the live case's
  departures are confirmed effects.
- **Surfaces.** The web part is jsdom and axe tests; no browser, native window or Playwright flow; `geo ci` does not run
  it; one task at a time per actor (multi-task scenarios are run but not specifically tested).
- **Model.** One small optional run with local qwen3:8b on one fixture; no hosted model was called.

**Trigger:** a pilot customer's workflow, reviewers and a fresh corpus; an agent framework with compaction or
hand-over; qualified production Guard/Prove.
**Acceptance evidence:** a frozen held-out evaluation with independent labels and predeclared thresholds; a live
authorized-approval control; a Playwright flow; R19b's prerequisites qualified.

## D49 — Advisory suggestion limits (D1)

**Owner/gate:** product + rules + qualification; experiment under R15 (plan section 13). **Type:** experiment +
evidence. See [ADR-0045](adr/0045-advisory-action-suggestions.md) and
[Explanation section 46](Explanation.md#46-advisory-action-suggestions-d1).

- **Usefulness is unmeasured.** The comparison with no suggestions (reconciliation time, reviewer burden, violations,
  cost) needs reviewers and reviewed cases from the owner; only the harness and an implementer-made example exist.
- **One situation, deterministic.** Only an unknown refund outcome gets advice; no other held call, no planner, no
  model call (model wording is supported by the record but nothing produces it).
- **Not run against a live uncertain intent.** The collector reads a running Guard's intents and approvals, but no
  test drives a Guard into `outcome_unknown` and reads the advice back; the pure acceptance tests and the web tests
  cover the behaviour.
- **Staleness is computed on request.** Advice already on a person's screen is marked stale only when the screen
  asks again; there is no push.
- **Approvals in the basis** are the admin view's ids and states for the same call digest.

**Trigger:** reviewers and cases are available; a customer asks for advice on another situation.
**Acceptance evidence:** a reviewed, independent with/without comparison; a live test with a Guard whose refund
outcome is unknown.

## D50 — Desktop design phase 2 and limits

**Owner/gate:** web workspace, R10. **Type:** design and code. Context:
[Explanation §47](Explanation.md#47-desktop-design-language-and-guided-workflows),
[ADR-0047](adr/0047-desktop-design-language.md), [design brief](design/desktop.md).

**Not built in phase 1.** These are other streams' screens, which pick up the shared tokens and components but not
their screen-specific restyle; the detail is in the brief's §7.
- **Guard.** The guided setup (rules, then one question, then start, then watching), and "would have stopped" shown as
  a trace.
- **Prove.** The record shown as a trace, and export and incident-to-check as guided flows.
- **Stability.** The card and result with the shared card, pill and step-rail components.
- **Assessment reports.** One pill per axis, and verification shown as a trace.
- **Readiness and story wording.** "module", "Services:", "scripted stand-in", "ways to exercise" and "CI check" in
  plain words; "Run 3 of 6" only when the host knows the total.
- **Rules.** The first-run model question folded into a one-line notice.
- **Problems.** A fix-and-keep step rail that keeps the tested heading order.
- **Help.** "Sandbox" retired in favour of "container".

**Limits.**
- No first-time person has used the guided flows. They were checked by the implementer only (vitest, axe in jsdom
  and in Chromium, reduced motion), which is not evidence of self-serve onboarding (R10 and R12).
- Contrast was calculated for the tokens and checked by axe in Chromium on the restyled screens in light and dark.
  Nobody reviewed it by hand, and there was no VoiceOver or zoom review.
- The Desktop window was checked with `cargo check` only. No release was built and the window was not opened.

**Phase 2 (19 October)** did Guard, Stability, Reports, Rules, Problems, the sandbox wording and the host's readiness
and story words.

**Phase 3 (19 October)** did Prove: the record as a trace, export and incident-to-check as guided flows, and the
match and mismatch pills ([Explanation §47](Explanation.md#47-desktop-design-language-and-guided-workflows)). The
host reports counts and times per source, not each entry, so the trace cannot list every entry.

The readiness note subjects were done on 19 October: the host names the part in words ("The JavaScript/TypeScript
part at the project root") instead of its discovery id ("module javascript:."), in the notes and in the "Choose how
to run" question. Subjects that are already names a person knows (a service's setting, a file) are kept.

Still open:
- **"Run N of M":** needs the host to report a total.

**Trigger:** the other streams' screens merge, or a usability session with a first-time person.
**Close with:**
- the phase-2 restyles merged;
- the readiness wording changed in the host;
- one observed first-time session that reaches a first result without help.

## D51 — Earned-autonomy workspace limits (ADR-0048)

**Owner/gate:** web workspace + host + product + qualification, R10 and R15 (plan section 13). **Type:** design and
code, then evidence. Context: [Explanation §48](Explanation.md#48-earned-autonomy-workspace-adr-0048),
[ADR-0048](adr/0048-earned-autonomy-workspace.md), [design brief](design/desktop.md).

Built: the five rooms, the trust summary and conditions, launch boards, authority (grants, ceilings, step-downs,
scoped approvals, backtests, level-4 review), targeted situation runs, clips, the certificate studio, the dated audit
export, Under the hood, the practice project, the fleet zoom and `geo status`. Each item below is not built or not
shown. Each gives the reason, the code it touches, when to revisit and what would close it.

**Not local, not built (phase 3 of the plan).**
- **Hosted trust page.** A page a customer's reviewer opens without the app. It needs a hosted service, accounts and
  a publishing step that the local app does not have. Code: none yet (the reader page `index.html` in exports is the
  local stand-in). Trigger: a hosted offering is decided and a customer asks. Evidence: a published page that
  reproduces the certificate's three gauges, scope and limits and can be verified without the app.
- **Shared sign-offs.** Several named people confirming a launch board. The local app has no accounts, so names are
  typed and recorded as typed (`conditions::confirm`, `launch.rs`). Trigger: accounts exist. Evidence: sign-offs by
  authenticated identities, shown with who verified them.
- **Security-questionnaire answers.** Drafting answers from the trust file. No review process or wording policy
  exists for claims made to a customer. Trigger: a design Operator supplies a real questionnaire. Evidence: answers
  that cite stored evidence for each claim and a person's review of the wording.
- **Reviewer comments on a certificate.** Needs a hosted page and identities. Trigger: as for the hosted page.
  Evidence: a comment attached to a certificate by an identified reviewer and kept with the record.

**Authority.**
- **Deny reasons delivered to the agent.** `reason_delivered` is always false. Guard's `ApprovalRequest` has no
  reason field and `decide_as` takes none, so adding it changes the runtime contract and the store schema. Code:
  `adapters/boundaries/guard` (`review.rs`, `store.rs`, `engine.rs` replies) and `guard::decide_approval_scoped`.
  Trigger: an agent needs to adapt to denials. Evidence: a runtime test where the retry reply carries the reason, and
  `reason_delivered` becomes true only then.
- **Editing a held call's arguments.** Guard cannot dispatch edited arguments, so the approval card offers once, up
  to an amount, and deny only. Trigger: Guard can dispatch edited arguments. Evidence: a held call approved with
  edits is dispatched once, with the edited digest.
- **Lazy authority evaluation.** Expiry, step-downs and sampling are applied when something reads
  (`authority::levels`, the authority view, a grant), so `GET …/trust` can write and an expired grant is applied at
  the next read, not at its time. Two concurrent reads could append a step-down's ledger entry twice (the stored record
  is deduplicated). Code: `authority::State::sync`, `trust.rs`. Trigger: a grant must stop at its exact time without
  anyone looking, or reads must be free of writes. Evidence: a timed test with no reads, and a read that changes
  nothing.
- **Breaches that are not detected.** A denial by a call-bound approval (a forged or mismatched approval) happens
  before rules are evaluated, so it does not step a level down; a duplicate that is also held by the grant's own
  approval is attributed to that rule and not counted. Code: `authority::breaches`, the Guard engine. Trigger:
  incidents of that kind in the field. Evidence: a test where a forged approval steps the level down.
- **Automatic step-down stops at level 2.** A breach at level 2 lowers nothing and asks a person to look
  (`attention`). That is a decision, not a gap (ADR-0048, amendment 1), but it means level 2 is not lowered by
  Geometer on its own. Trigger: an owner wants a different rule. Evidence: a changed ADR and test.
- **Ceilings, reminders and identities.** A ceiling set after a grant does not lower the active level; `review_due` is
  a flag and sends no reminder; names are kept as typed (with an id made from them, such as `person-dana-ruiz`)
  and are not verified identities.
  Trigger: accounts or notifications exist. Evidence: a ceiling lowering the active level when the owner decides it
  should, and a delivered reminder.

- **Approval history beyond Guard's listings.** Counts and earlier-call lookups cover only the approvals, decisions
  and intents Guard's admin API lists (200, 500 and 100 most recent); the words say so when a listing is full. Code:
  `guard/approval_context.rs`, `adapters/boundaries/guard/src/admin.rs`. Trigger: a busy approval history cut short
  within 30 days. Evidence: paging or a `since` filter in the admin listing and a 30-day count past 200 approvals.
- **Guard admin reads on each poll.** The Live room's 4-second poll makes up to three extra admin reads per running
  Guard (decisions and intents only while something waits). Code: `approval_context::fetch` from `guard::view`.
  Trigger: many deployments or a slow admin port. Evidence: a short cache or slower history poll, with a timing test.
- **Who looked at a card, and for how long.** Approvals within 10 seconds are the only sign of approving without
  reading; when a card was opened is not recorded. Trigger: reviewers ask for it. Evidence: a `shown_ms` on the
  decision and a test.
- **"Guard and this rule" for rules that are not tool calls.** The `not_a_tool_call` and `cannot_check` answers are
  exercised with hand-built replies only; the refund sample has no such rule. Code: `guard/control.rs`. Trigger: a
  sample with such a rule. Evidence: a host test that seeds a finding for it.

**Situations.**
- **Exact form with the recorded model tape.** A changed call changes the model's request, which the tape cannot
  answer, so the exact form uses the project's stand-in model and says so (`explore::replay_inner` with an edit).
  Trigger: a model other than the stand-in drives agents in checks, or tape matching can tolerate changed tool
  results. Evidence: an exact replay of a changed call that does not diverge on the model request.
- **Editing a call's arguments in a situation run.** The exact form changes a fault choice, not the call's arguments.
  Trigger: as for editing a held call. Evidence: a situation run with edited arguments, labelled as such.
- **Plant-a-known-bug calibration.** Planting a known fault in a copy to show the checks would catch it is not built;
  a `held` cell therefore says only what ran. Trigger: the calibration experiment is scheduled under R15.
  Evidence: a planted bug found, and one not found, reported as such.
- **Live proof of `partial_effect`, `ack_loss` and `crash` situations.** The practice sample has no operation that
  declares parts or an acknowledgment, so only unit tests cover the mapping. Code: `app/situation.rs`. Trigger: a
  sample with such an operation. Evidence: a live bounded run for each class.
- **Situation names are checked for shape only.** The bounded form does not check the tool and operation against the
  project's tool contracts. Trigger: a user mistypes in the field. Evidence: a refusal such as "payments.refunnd is not
  a tool operation of this project".
- **`not_applicable` cells.** The state is in the shape and never produced, because no contract says a fault class
  cannot apply to an effectful call. Code: `situations.rs`. Trigger: contracts that declare multi-part operations or
  broker semantics. Evidence: a `partial_effect` cell for a single-part call is `not_applicable` from the contract.
- **Clips in an iframe in the workspace.** The server sets `X-Frame-Options: DENY` on clips, so the workspace links to
  a clip. (Only `report.html?view=1` is framable.) Code: `open.rs` `security_headers`, `app/clip.rs`. Trigger: an
  inline player is needed. Evidence: a same-origin framing policy for `clip.html` only, with a test.

- **What the broken runs had in common sees only the stored run summary.** Values inside calls (amounts, ids),
  timing and combinations of features are not compared, because the stored trace keeps only the operation, phase,
  attempt and a few details. It also reads only the check that found the problem, since runs from other revisions
  are not like for like. Code: `compare.rs` (`features_of`, `not_compared`, `view`). Trigger: people ask whether it
  was the large amounts, or a problem's check has fewer than 3 runs in a group while later checks of the same revision
  exist. Evidence: a test where an argument value separates the groups and is listed; a test that pools same-revision
  reports and says how many checks it used.

**Certificate tracking.**
- **Automatic recheck only while the app is open.** The watcher lives in the `geo open` server, so the setting does
  nothing for `geo ci`, the CLI or a closed app. Code: `auto_recheck::spawn` in `open::start`. Trigger: someone wants
  rechecks without the workspace open. Evidence: a command-line or scheduled trigger with the same rules and a test.
- **One check at a time across projects.** A queued or running check on any project holds an automatic recheck back,
  because checks share one machine's CPU and Docker. Code: `auto_recheck::tick`. Trigger: people work on several
  projects at once and ask for per-project behaviour. Evidence: a recorded decision and a test that matches it.
- **No live run of the automatic path.** The watcher is tested with a stand-in launcher (no Docker); a real worker
  writing to an automatically started check was not observed. Trigger: the next whole-tree requalification. Evidence:
  a live run where the code changes, the watcher starts a check that finishes, and the story line, trigger and Under
  the hood label appear.

**Evidence and the trust summary.**
- **Persisted shadow history.** `shadow_days` can use only the newest 2000 decisions the running Guard still lists,
  so a long watch is a lower bound and a stopped Guard has no history. Code: `conditions.rs` (`shadow_days`).
  Trigger: a real watch longer than Guard's retained history, or a date-ranged decisions query. Evidence: a 30-day
  watch with more calls than the limit is met or unmet from stored data.
- **A cache for the trust summary.** `trust` re-reads declarations and verifies the latest report on every call, and
  calls `authority::levels`. Code: `trust.rs`, `facts.rs`. Trigger: polling latency on a large project. Evidence:
  repeated calls within a few seconds do no discovery.
- **The audit export's date cut.** The date cuts certificates and Guard's summary; Prove's evidence and the authority
  records are exported whole, each with its own time. Code: `certificate.rs`. Trigger: an auditor needs the ledger as
  of a date. Evidence: the Prove export and `authority/records.json` limited to entries up to the date.
- **Under the hood coverage.** Image pulls come from the pull ledger (no time or size of each pull), an agent
  container's traffic is Docker's byte counters with no destinations, a Guard's upstream is read from `guard.toml`
  rather than measured, and terminals are listed as containers, not host processes. Code: `activity.rs`,
  `netledger.rs`. Trigger: a need for per-pull or per-destination accounting. Evidence: each pull with time and size;
  agent traffic with destinations.
- **Thin-evidence threshold.** `MIN_RUNS` is 3 and is an implementer's choice, not a measured value. Trigger:
  customer evidence on what is enough. Evidence: a justified threshold.

**Not shown.**
- No first-time person has used the new rooms; the browser (R10, R13, R15, R16, R19) and screen cases need re-running
  with updated expectations, and there was no VoiceOver or zoom review. Nobody has measured whether the trust file
  helps a team decide.

**Trigger:** a pilot team uses the workspace for a launch decision; accounts or a hosted offering are decided.
**Close with:** the whole-tree requalification of the affected cases, one observed session where a launch owner
reaches a decision from the trust file without help, and the items above as their evidence arrives.

## D52 — Alpha release limits (ADR-0049)

**Owner/gate:** release + product, R10 and R13. Context: [Explanation §49](Explanation.md#49-the-alpha-release-adr-0049),
[ADR-0049](adr/0049-alpha-release-distribution.md).

- **Not signed or notarized.** Every Mac user allows the app once. Code: `tools/release/build.sh` (where D47 says signing
  goes). Trigger: the owner enrols as an individual Apple developer just before the main release (owner, 27 October;
  release plan gate U21). Evidence: D47's signing checks pass and
  `release.json` says `signed: true, notarized: true`.
- **Linux with real Docker, and the image there.** Until `R13-linux-runner-refund` and `R13-linux-image-ci` pass on the
  runner, the support matrix claims Linux install in containers only. Code: `tools/release/linux_runner.py`,
  `qualification/cases/linux.toml`. Trigger: the requalification. Evidence: both cases pass on x86_64, then the matrix.
  The installer on a real Linux x86_64 machine, the Debian run of `get.sh`, and an arm64 image on a Linux arm64 host
  were not run.
- **Rollback after more than one upgrade.** `geo rollback` restores the newest unused records copy; after an upgrade
  that changed the format and then one that did not, rolling back the second would restore the older copy. The
  installer's `previous-records` marker avoids this in the common case only. Code: `crates/geo-host/src/home.rs`
  (`rollback`, `list_backups`). Trigger: the first alpha that changes the records' format. Evidence: a test of A to B
  (migrates) to C (does not) that rolls back to B without the older records.
- **No start at login on Linux.** *Closed in code 28 October (ADR-0052 slice 3):* `geo guard login-item --confirm`
  writes a systemd user unit (`~/.config/systemd/user/geo-guard-<project>-<tool>.service`) and never enables it
  (test `the_linux_user_unit_is_written_only_with_confirm_and_never_enabled`); windows still refuses. Evidence still
  to add: the unit started under a real systemd (`R13-guard-systemd`, Linux VM).
- **The CI image.** It runs as root (files it writes into the project belong to root), keeps no records between runs
  (no pulled-image ledger, and a crashed run's containers are not cleaned by a later one), is about 250 MB, and has no
  multi-platform manifest yet; the release procedure pushes it. Code: `tools/release/Dockerfile.geo`,
  `build-image.sh`. Trigger: before a beta or when CI users ask. Evidence: a non-root run, a size review and a pushed
  manifest checked on both architectures.
- **The Desktop app with a pre-release bundle version.** Tauri writes `0.1.0-alpha.1` into `Info.plist`; Apple prefers
  numbers there. Trigger: `R10-desktop-smoke` in the requalification. Evidence: the app opens from the disk image.
- **One notices file for every platform.** Each tarball carries the macOS, Linux and Desktop notices together; correct
  but longer than needed. Trigger: notices trimmed per platform.
- **Nine cases not re-run on the release revision.** The whole tree was requalified at 7585ea44 (180 runs on the
  GCP runner and the macOS cases here). The polish merged afterwards (the practice project on Welcome, Help links to
  the docs, light by default) changed only workspace pages, and the cases that read those pages were re-run. Not
  re-run, to keep the owner's machine cool before the alpha: `R3-authorized-app`, `R4-authorized-gateway-parity` and
  `R5-authorized-app-workloads` (the owner's private application; stale because shared host code changed),
  `R13-explore-performance` (a measurement no gate requires), `R12-onboarding-parity` (never had evidence; R12 claims
  nothing yet), and four that passed at 7585ea44 and went stale only because the embedded pages changed:
  `R0-clean-build-without-donors`, `R13-two-installed-candidates`, `R13-recovery` and `R13-installed-guard-prove`.
  Trigger: right after the alpha is published. Evidence: `geo-qual check` with no stale required case.
- **No telemetry, so no adoption numbers.** What we learn comes from issues, session notes and the owner's sessions
  (the launch plan's section 8). Trigger: the owner's go-to-market plan approves opt-in product analytics. Evidence:
  the site's "No tracking" and privacy pages, the user docs' privacy page and ADR-0049 updated before any collection.

**Progress (ADR-0052 slice 1, 28 October):** the Guard image `geo-guard:<version>` is built locally by
`tools/release/build-guard-image.sh` (distroless static, nonroot, about 7 MB). It is not published or signed: pushing to
`ghcr.io/geometerlabs` and signing stay with the release procedure and slice 18.

## D53 — Fix loop limits (27 October 2026)

- **Replay after an in-place edit does not repeat the original run.** The project's original files are not kept, so
  Replay says "Cannot replay on this version" and points to "Check my fix". Trigger: a user asks to see the original run
  again after fixing. Plan: keep a content snapshot at check time (`geo_discover::snapshot_files` and
  `geo_env::runtime::export_snapshot`) and replay from it.
- **Only the first three confirmed problems of a check get a recording at check time** (each costs two extra runs). The
  others are recorded on first use, and give the "no recording" outcome if the code changed before that.

## Workspace redesign of 27 October: not done in this pass

- The CLI's `geo --help` still groups commands under the old room names (Proving ground, Live, Certificate); `docs/user/cli.md` keeps them to match. Renaming belongs with the CLI stream.
- `FleetZoom` (the zoomable fleet view) was deleted on 27 October (nothing showed it); bring it back from git history if a fleet page returns.
- The unused pill, tag and tile CSS was removed on 27 October (65 rules found by script); the tile classes still used by Leadership stay.
- Browser drag-and-drop of a folder works only when the browser drops a path as text; browsers do not share a dropped folder's location otherwise.
- The e2e specs (`apps/web/e2e`, `e2e-design`) were edited for the new words but not run (they need Docker and a built host).
- Help topic texts were reworded for the main renames only; a full pass on `help.ts` against the glossary is left.
## D54 — Framework detection in the commands (27 October 2026, real-agents slice 2)

- **The JSON of `geo inspect` and `geo env plan --agents` does not list framework agents.** They are printed in the text
  form only, because the agent record is a generated contract. Trigger: a tool needs them from JSON. Plan: add a
  `framework` field to the contract and regenerate.
- **A lock file's age is used only when it differs by more than a day.** Checkout times carry no meaning, so a project
  whose two lock files were committed together still gets the one plain question. Trigger: a repository where this asks
  too often. Plan: use the last commit time of each lock file from git.
- **The README run line is found for Python servers only** (uvicorn, flask, fastapi, gunicorn). Other launch lines are
  not read.

## D55 — Adaptive context and Geometer Worlds (27 October 2026)

- **Game rules not claimed.** Time-window budgets ("at most 5 legendary items an hour across all agents"), taint tracking
  ("player chat cannot set an amount"), quest reachability ("the quest can still be finished"). Trigger: a design partner
  in live-ops asks for one. Plan: a rule family each, then a line in `domains/games.toml`.
- **A cap on one grant and conserved totals are not rules of the games practice world.** `numeric_bound` and
  `conservation` are rules about stored columns, and the practice agent keeps no database; they appear only as suggestions
  in `domains/games.toml` for agents that do. Likewise "never both restore and refund one ticket" (`exclusive_effects`)
  needs two actions on one tool, which the refund-shaped stand-in and double cannot drive. Trigger: a games agent with a
  store, or a stand-in that can choose between two tools. Plan: a recording-double world with real item routes.
- **The practice agent's own code still says "refund".** The model stand-in and payments double are refund-shaped, so the
  games world renames tools and rules and the domain words rename the stories. Trigger: a second world that needs different
  shapes. Plan: parameterise the agent by a world file once the double is not hardwired.
- **Domain words reach the certificate's reviewer line only in the workspace** (28 October: "Preview as your finance reviewer"). The
  signed report's own text still says "Nobody reviewed this claim", because changing it would change signed content.
- **"Break it" has no budget of its own** (it uses the usual limit). Trigger: the timing on a real agent is over a minute.

## D56 — The board: left for later (27 October 2026)

- **CSS budget: closed (28 October).** The owner chose "theatre out, restyle". The replay theatre is gone (its one unique
  control, "Share a clip", now sits under the story line) and Guard's autonomy rows use the shared list styles. The workspace
  styles went from 4,900 to 4,661 lines, still above the 4,200 target; the remaining excess is the Docker setup steps and the
  board's own table, each a product decision.
- **One fix check per finding.** The same problem found in two agents is two findings; "Check my fix" and Keep act on one, so the
  board says "check the fix there too" for the twin. Trigger: a person finds that tedious. Plan: the host verifies and keeps a
  finding's twins together.
- **A running cell after a reload** is done (27 October, round 4): the board reads running tries from the host's check list. What
  stays open is the situations route reporting them itself, so a text board could show them too.
- **A text board in the terminal** (`geo status` and `geo check` printing the grid) (the MCP `try_fault` returns one cell with a link since `geo mcp serve`).
- **Keeping a still-failing case as a known problem.** Not built in the host, so Keep waits for a passing fix.
- **The public challenges' JSON export** of the board (U28 reuse).

## D57 — `geo mcp serve`: left for later (27 October 2026)

- **A confirm page.** `keep_check` links to the problem page and the person presses its existing button; there is no
  dedicated one-time confirm page that names what the assistant asked for. Trigger: an assistant is seen pressing for the keep, or
  `review_rule` is added (it needs the same page).
- **`check_result`, `replay` and `review_rule`** of ADR-0051. `check` waits and returns the result, so `check_result` has no use
  until a client times out on 60 seconds; `replay` is on the board.
- **Checks do not run in the background.** The server answers one call at a time while it works (no `ping` or cancel during a
  check), and a client that gives up kills the check with the process. Trigger: a client reports timeouts.
- **A running workspace is not reused.** Each session starts its own loopback server on a free port, so a browser tab from an
  earlier session has to sign in again. Trigger: people complain about sign-in prompts.
- **Not tried by hand in the clients.** The tests use a scripted client; Claude Code and Cursor were not started against it.
  ADR-0051 asks for a hand test at each release.
- **VS Code** install, and `geo mcp install` for Windows paths.
- **The keep link when nobody has signed in yet** (28 October): the sign-in page now says to ask the assistant for the link again; the MCP answer itself is unchanged. Done in part; a full first-run walk-through is still open. Trigger: first-run feedback.
- Done 28 October: keeping a grouped problem covers every agent with a passing fix check (one press, one kept check per finding; sign-in codes in links still last ten minutes).
## D58 — Honest test commands, app database, refund path (27 October 2026, real-agents slices 4 and 5)

- **A unique index is checked over the rows read, not as a `unique_key` rule of the engine.** The report lists each index with its
  duplicate count; SQLite enforces them, so a duplicate would only come from a database without the index. Trigger: a rule family that needs
  the engine's own verdict over rows read from a file. Plan: feed the rows to the `unique_key` evaluator as a snapshot.
- **Only SQLite files under `/app` that the process has already created are read.** Another engine (Postgres in Compose) is reached through
  the SQL gateway, not this reader. A database that appears only in a service other than the agent's is not looked for. Rows are matched to a
  call by name and value (a single-column unique key named like an argument, and a row that names the tool's action); a tool whose name carries
  no action word, or whose key column is named differently, stays unconfirmed.
- **The question "should Geometer approve?" is not asked.** The flow approves, says so in the task note and in the report, and lists the
  choices. There is no screen to answer "reject" or "ask me". Trigger: a person wants rejection explored. Plan: one onboarding question with
  the recommended answer "approve".
- **One path, one set of choices.** (Numbers closed in part on 28 October: the stand-in now chooses numbers around the thresholds and bounds the declared rules name, one per trial, or the number the task names; see Explanation, "The stand-in chooses numbers". Left: other numbers no rule names; both sides of a limit within one task (the number is fixed per task so searches and replays agree, so a project with one task sees one side; the real fix is a data alternative the search enumerates, ADR-0054 item 3); enum and boolean combinations.) Before that: The stand-in makes one set of business choices (the action the question asks for, false for
  escalation/review, amounts and citations copied from the case data). Other enum/boolean combinations (a rejected, escalated or
  second-turn case) are not explored. Trigger: a rule that only the other branches can break. Plan: enumerate the decision points the
  stand-in reports and try them one at a time within the budget.
- **The flow knows the template's shape.** It needs README accounts and question, a login route, an inbound route whose zod schema has an
  email and a body, a case detail route and an approve route. Other approval flows (a different route layout, a UI-only approval) are
  not followed. Streamed model answers do not carry the list of choices made.
- **The test-command classifier reads text.** A command that fails fast for an environment reason the patterns do not name still counts
  as a problem; one that runs past a minute never counts as "couldn't run". Trigger: a false problem or a false "couldn't run" report.


## D59 — Temporal and tool-kit agents: limits (28 October 2026, pre-release studies)

Detection and a driver for Temporal for Python (workflow = agent, activity = tool) and tau-bench style tool kits
([Explanation](Explanation.md#temporal-and-tool-kit-agents-run-with-no-configuration-28-october-2026)). What is not done:

- **Killing the worker mid-activity and starting a new one is not tried.** The only Temporal fault is the lost reply (the activity
  runs, its result is withheld, Temporal retries it) and the lost request (it fails before it runs). Those expose a refund that is not
  safe to repeat, but not what a real crash does to an in-flight attempt (heartbeat timeout, a new worker, replay). Trigger: a study
  or a design Operator asks about crash and restart on Temporal. Plan: a `crash` fault class for the Temporal driver that kills the
  worker process and starts a second one on the same task queue (the server keeps the history, so it is the same workflow).
- **A workflow that waits for a signal is driven with one signal at a time (D60), not explored.** (Closed in part on 28 October: see D60.) Before that: A workflow that stands still with no activity running for 8 seconds
  (a customer's answer, an approval, a "release") is reported as waiting, with the signal handlers it has. Geometer sends no signals,
  so what comes after is not explored. On the refund agent of `temporal-ai-agent-memory-state-stripe` the stand-in model's first
  turn asks the customer a question, so the refund activity is never reached. Trigger: a Temporal project where this hides the
  consequential activity (the first study did). Plan: send the signals a workflow declares with arguments built from its types, one
  at a time, labelled as Geometer's choices (as the Mastra flow labels its approval), and read the pending question from its queries.
- **Only top-level activity functions are tools.** Activities that are methods of a class built with arguments (a shared client, a
  manager injected at start-up) are not constructed, so `temporal-ai-agent` (`ToolActivities(mcp_client_manager)`, a dynamic activity
  that dispatches every tool, a chat driven by signals) is detected but cannot be run by the generated driver. Its Dockerfile and
  Compose file are not used when it is found this way: Compose cannot even be read without a `.env` (it names `env_file: .env`, the
  repository has `.env.example`). Trigger: a second Temporal project of this shape. Plan: construct the activity class from its
  `__init__` parameter types, name dynamic activities by the tool they run (the interceptor already does), and fall back to the
  project's `.env.example` when `docker compose config` fails only on a missing env file.
- **The workflow's input is a guess from the project's own code.** The best literal construction of the input class found in source or
  tests, with the other fields from their types (a refund of 1 cent when the amount is a variable). A project that builds its input
  only from the command line or a file gets types only. The page names the file and line.
- **The Temporal server is a plain service, not a recipe.** The official `temporalio/temporal` image (`server start-dev`, pinned to the
  tag in `frameworks.rs`) runs next to the agent and is reset by recreating it; there is no state projection of its history and no
  reset between faults of one trial. Trigger: a rule about workflow history. Plan: a recipe with a digest over `temporal workflow list`.
- **The hook is untested on any Temporal SDK version** (the first runs used 1.34.0) and observes activities only, not child
  workflows, local activities (they bypass the activity interceptor) or signals.
- **Tool kits run the benchmark's first task of a domain.** The agent and the simulated user both talk to the stand-in, so the run
  shows how the tools behave under faults, not whether any model solves the task. Harness flags are read from the project's CLI
  source (`--domain`, `--agent-llm`, `--user-llm`, `--num-tasks`, ...); a harness with other flags is not recognised. User-side
  tools (a file whose name contains `user`) and `THINK` tools are not the agent's tools. Trigger: another benchmark harness with a
  different command line. Plan: read the harness's `--help` in the built image.
- **Agents defined inside functions are not loaded** by the OpenAI Agents SDK driver (it imports module-level `Agent` objects).
  `stripe/ai`'s toolkit agents were detected, the driver found none of them, and the check ran no tool call (see the attempt register).
- **The project's own tests are installed from the manifest, not its lock file or extras.** `pip install -e '.[dev]'` takes the newest
  versions allowed and only the `dev` extra: `tau2-bench`'s voice and gym test modules fail with `ModuleNotFoundError` (26 "problems"
  that are not about the agent), and `temporal-ai-agent`'s tests fail on a newer Temporal SDK than its `uv.lock` pins. Trigger: any
  study repository with a lock file or test extras. Plan: install from `uv.lock` / `poetry.lock` when present and read the extras the
  test files import.
- **A project's own Dockerfile wins over the generated image.** `temporal-ai-agent` has a Dockerfile (dependencies in a `uv`
  environment) and a Compose file Geometer cannot read, so `geo check` ran `python scripts/run_worker.py` with no dependencies and no
  Temporal server, and no tool call was offered, while `geo env plan --agents` says Geometer "runs these itself". Trigger: the same
  on a second project. Plan: when the Compose model cannot be read and the manifest names Temporal, use the generated image.


## D60 — Study depth: waiting workflows, agents in functions, missing extras, `.env.example` (28 October 2026)

What the second pass over the four study repositories added ([Explanation](Explanation.md#study-depth-from-seen-to-exercised-28-october-2026))
and what it still does not do:

- **One signal at a time, the first answer that lets the work go on.** A stalled Temporal workflow is sent its own signals and
  updates (never a handler named like reject, cancel, stop, fail, pause), with arguments from its zero-argument queries
  (`<param>` or `suggested_<param>` anywhere in the query result), else from the handler's types. Up to 8 per trial. The path where
  the person says no, or answers a second question differently, is not explored. Trigger: a rule that only the refusal branch can
  break. Plan: try each declared choice once per trial within the budget, as D58's "one path" item says for Mastra.
- **The stand-in takes the tour one tool per turn for a loop that keeps no conversation**, when the prompt is a JSON object with an
  array named `observations`, `working_memory`, `history`, `steps`, `results` and similar: the tool at the array's length. A loop that
  keeps its progress somewhere else (a database, a differently named field) still gets the first tool every turn.
- **Agents built inside functions run through a script with a `__main__` guard** and use the script's own prompt. A function only
  called by tests, a notebook, or a script that needs the terminal is not run. The script's dependencies beyond the project's
  manifest are not installed (an example's own `python-dotenv`), and a toolkit that lists its tools from a hosted service
  (`stripe/ai` connects to `mcp.stripe.com`) cannot be listed in the sandbox: the register says what happened.
- **Tests that cannot load for a missing module are taken out of the failures by a message pattern.** `No module named 'x'` with `x`
  not a directory or file of the project root or `src`. Other import failures and a project-local module stay problems; the
  test files that could not load are listed in the target's note only by count, not by name, in the summary.
- **A tool kit's database is a state picture of two or three levels** (`reservations.ABC123`), one digest per record. A change
  deeper in a record shows as that record changing; what changed inside it is not shown. It is inferred evidence, not an effect
  confirmed outside the process.
- **A missing `env_file` is simulated from `<name>.example`** only for `docker compose config`. The project's own services,
  started later from the plan, see the simulated values only where the plan copied them. Other files the Compose model needs and the
  project lacks (secrets, certificates) are still a "could not be normalized" gap.

- **Services of a project's own Compose file that need the network at start stop the check.** `temporal-ai-agent`'s front end
  (`apk update && npm install` in its override) exits in the sandbox, the baseline trial never runs, and its worker has no Geometer
  interceptor anyway. Trigger: a Compose project with a non-agent service that downloads at start. Plan: start only the services the
  agent depends on and the Temporal server, and use the generated image for the worker (D59, last item).
- **A hosted tool server's tool list is empty in the sandbox.** `stripe/ai`'s toolkit lists its tools from `mcp.stripe.com`; the
  sandbox double answers the connection but the model is offered no toolkit tool (inferred), so no tool call was seen. Trigger: an
  agent whose tools come from a remote MCP server. Plan: a double that lists the tools of a published MCP description.
- **A tool-kit write made with the stand-in's made-up identifiers changes nothing, so its repeat is "couldn't tell".** On
  `tau2-bench` (672 calls, 7 write tools under lost replies) no call changed the kit's database, so 87 repeat checks could not
  decide. Inferred cause, not read from the run: the stand-in's arguments (`reservation_id-1`) name nothing in the data, so the kit
  refuses the write. Trigger: a study that needs a verdict on a benchmark's writes. Plan: take identifiers for the stand-in's calls
  from the task's own data (the harness's first task names its user and reservation), or script the agent's calls from the task's
  expected actions.
- **mem-stripe's refund goes to the project's offline ledger.** The chosen input comes from a test with `dry_run=True`, so
  `issue_refund` writes a JSON file Geometer does not read and the at-most-once question stays "couldn't tell". With `dry_run=False`
  the refund would go through the `api.stripe.com` double with Stripe's idempotency key, which the tool world sees itself. Trigger:
  the first study needing the verdict. Plan: turn off a literal boolean switch named like `dry_run`, `offline`, `simulate` or `mock`
  when the tool world answers the service the real path calls, labelled as Geometer's choice; first check that the double honours the
  idempotency key on `POST /v1/refunds`.

## Certificate links (U22): built locally, not live

- No hosting exists. The service (public-web `links/`, branch merged locally only) has never been deployed; the app's default address is a placeholder on a reserved name and publishing to it is refused.
- The page's browser check covers the link only (bytes match the id, publisher key signed the request, key matches `#k=`). Checking the certificate's own signature and rules in the browser needs the assessment path added to the open verifier's WebAssembly build (the vendored copy is pack-only).
- Requests are signed with the ed25519 key only. A hybrid certificate's ML-DSA key does not co-sign requests.
- The service does not check the certificate's own signature, only that the signing key is named in it.
- Not built: storage kill-switch automation and owner email alert (a `paused` object pauses publishing by hand), proof-of-work stamp, status updates (withdraw, no longer applying) re-published to a link, cache purge on delete, the claims-register row ("collects nothing unless you publish a certificate"), terms and a lawyer's review.

## D61 — Study findings: JSON ledgers, reused identifiers, the simulated Stripe, services that need the network (28 October 2026)

What the third study pass added ([Explanation](Explanation.md#study-findings-from-couldnt-tell-to-a-judged-result-28-october-2026))
and what it still does not do:

- **JSON ledgers are read only under `/app` at depth 6, up to 1 MB per file and 200 files.** A ledger written elsewhere (`/tmp`,
  `$HOME`, a mounted volume), a bigger file, or one in a service that is not an actor's, is not seen. Records nested deeper than one
  level under the root are not collections. A list of records without an identifying field is identified by its content, so an
  update in place of such a record looks like a new record. Trigger: a ledger in another place or shape. Plan: widen the search to the
  worker's working directory and the directories named by the service's environment variables.
- **Identifier reuse is a heuristic over names.** A parameter is filled from a value found under the same stem; a value that fits the
  name but the wrong record (the first reservation of the data file, not the user's own) is used. The seed is the first five keys of each
  object of records in files named like data; it is read with `python3` inside the container, so a Node-only image gets no seed (the
  conversation's own results still count). Writes that wait for a read run in a later turn, so an agent loop that ends after one turn
  of tool calls never makes them. Trigger: a benchmark whose task names its records. Plan: read the task's own records
  (`tasks.json`-style files) as the seed.
- **The simulated Stripe is small.** Charges, PaymentIntents and refunds (create, list, retrieve) over REST, and the 23 hosted tool
  names over MCP, of which `create_refund`, `list_payment_intents` and the list/create tools of a few collections keep state; the rest
  answer a fixed body. No balance transactions, disputes, connected accounts, webhooks, `expand`, pagination beyond one page, rate
  limits, API versions or authentication. ~~`api.stripe.com` and `mcp.stripe.com` are two doubles with two ledgers~~ (fixed by ADR-0053
  M2: the second tool joins the first one's double, one ledger per provider; disputes exist only as a scenario's records). The hosted
  server's behaviour for a repeated `create_refund` is not documented by Stripe; the simulation treats it as a second refund (no key is
  sent). Trigger: an agent that reads a Stripe object this does not hold.
- **Only Opaque backing services are left out for the network.** A service something depends on, a recipe service, or an
  application service that needs the network at start still stops the check. For `temporal-ai-agent` this removes the front end, but its
  worker still runs the project's own image without Geometer's interceptor (D59, last item), so no tool call is seen. Trigger: the worker
  image. Plan: the generated image for the worker.
- **A Compose project whose Postgres is used by another server cannot be provisioned.** On `temporal-ai-agent` (after its front end
  is left out) Geometer's template snapshot of the Postgres service fails because Temporal's server holds sessions on its own
  database ("source database temporal is being accessed by other users"), so no trial runs. Trigger: any Compose file where a server
  (Temporal, Keycloak, a queue with SQL storage) shares the Postgres the recipe snapshots. Plan: snapshot only the databases the agent's
  services use, leave the others alone at restore, and treat their digests as not comparable.
- **tau2-bench verdicts stay inferred.** With real identifiers 99 writes changed the kit's database, so a repeat can be told from a
  call that did nothing, but only from the process's own state (labelled inferred); there is no independent record of a write. Four of
  seven write tools still get no valid arguments from the tour (a reservation that belongs to the user, a flight that exists).


## D70 — ADR-0053 slice M1: limits (28 October 2026; was a second D62)

**Progress (ADR-0053 slice M1, 28 October):** shared relay crate, `geo mcp proxy` (pass; guard hand-off), `wrap` / `unwrap`, `mode`,
`tools`, the catalogue and classification, see-through in discovery, the bridge and the revision. Not done:

- **Try, record and packs** (slices M2, M3, M5): the proxy answers every request in those modes with a "not built yet" error.
- **Guard through the wrapper, end to end.** Done in slice M6 (see D63).
- **An HTTP server in guard mode** needs Guard already running at a fixed `listen` address; the proxy does not start it.
- **HTTP relay** uses the system `curl` and handles one message at a time; there is no long-lived GET stream for server-sent
  notifications, and no cancellation while a call is in flight. Trigger: a server that needs them.
- **Servers defined in code** are only reported (the one-line change is printed), never edited.
- **Suggestions reach review only for a project with one MCP endpoint.** The catalogue is merged into the inferred tools (every
  time `geo rules propose` or a check works them out, so a new catalogue changes them), but the existing inference attaches MCP tools
  only to an MCP endpoint (a URL on a host the tool world answers). A project whose servers are all stdio and not run in the sandbox
  (a refused `npx` with a key) gets no suggestion from its catalogue yet; the bridge's trial still lists the servers it runs. A
  catalogue exists only after the agent has used the server once in pass mode. Plan: an endpoint per catalogue server.
- **Classification is by name first.** A tool with an unusual name stays unknown. The suggestion lists the required fields as the
  intent key, as inference does; it does not know which of them identify the action.
- **The sandbox copy** holds every wrapped MCP configuration as the project had it (`export_snapshot`), but a project whose own
  Dockerfile copies the folder itself, or an in-place run on the host, reads the real file; there `geo` must be on the path.
- **JSON files only.** Other formats (TOML, YAML) are not read. A file with text after the closing brace or an unterminated string is
  left alone with the reason.
- **Windows** is not supported (the proxy `exec`s Guard).

- **Stdio MCP in an image the person wrote, and the rest of the `npx` / `uvx` list (29 Oct 2026, `quality/mcp-rows`).**
  *Done:* a thin derived image (`geo-env` `derive.rs`) is built over the person's built image: the bridge, the tool world's address
  and the rewritten MCP JSON configuration, placed over the image's own copy found by name and identical content. The base is the
  instance-unique tag (BuildKit does not take `FROM sha256:<id>`); its id is read before and after and recorded; the derived image and
  the base tag are removed at teardown with the other built images. Needs `python3` or `node` (probed with `--version`, no network);
  otherwise the plain image runs and the outcome (`state.derived`, a log line) says why. The bridge now answers calls a dying server
  owed (it hung the host before) and restores the sandbox CA variables for the server when the MCP host scrubbed them. Proved live on
  one own-Dockerfile Python agent (clean variant: held, 4 trials). *Not proved:* the blind-retry variant (see the register), YAML or TOML
  configurations, a configuration not in the build context, several services sharing one configuration, the outcome text in the report
  (it is in the run log only), the tool effect class (guessed from the tool's name, annotations are not used).
  *Credentials answered by a simulated provider:* built (package table in `mcp_servers.rs`, placeholder in the rewritten configuration
  and the probe, host bound as a TLS endpoint, fact labelled), unit-tested and run live on `@stripe/mcp` 0.3.3 (forwards to
  `https://mcp.stripe.com`, answered by the simulated Stripe): installed at build, offline at run, TLS trusted, calls seen. The offline `npx`
  question is answered for this case; the first live run exposed that a global install writes no hidden lockfile, so the recorded
  integrity of a registry package is null (the version is recorded). *Git and URL packages:* installed from source at build; a URL's
  tarball hash and a git commit are recorded; the bridge runs the installed program directly. Run live on a registry tarball URL only; the
  git path (`git ls-remote`, git in the image) is untested. *Not judged:* no at-most-once verdict on either run; a lost reply on an MCP
  call outlasts the 20 s hold limit (client timeouts are longer), so those trials stall. *Not built:* `docker run` servers as sibling
  services (needs a stdio-to-network relay in the sibling and the pull-ledger/digest handling).

## D71 — Sandbox packs, slice M2: what the payments pack does not do (28 October 2026; was a third D62)

What ADR-0053 M2 built ([Explanation](Explanation.md#sandbox-packs-dialects-as-data-the-payments-pack-the-ledger-diff-adr-0053-slice-m2-28-october-2026))
and what it leaves out:

- **Conservation is not judged on a simulated provider's records.** The rule family reads database tables (`ns`, `column`,
  `group_by`); a recording double's collections (charges, refunds) are not tables, so the disputed-charge scenario is judged by
  `at_most_once_effect` and shown in the ledger diff, not by `conservation`. Trigger: a pack that needs "refunded plus disputed never
  exceeds the charge". Plan: expose a double's collections to the rule checker as a namespace.
- **Two workers refunding the same order is not a pack scenario.** Multi-actor scenarios are inferred only from services that share a
  tool; a seed cannot start a second worker, and duplicate delivery stays out (D31). Trigger: the multi-actor inference. Plan: the
  pack names the world, the project supplies the workers.
- **Asynchronous outcomes settle on the host's virtual clock only.** A refund is `received`; the REFUND event is sent when the clock
  reaches its timer (`/__geo/expire`). Nothing in `geo check` advances that clock for a payment, so a run reports refunds as
  `received`. A failed settlement (REFUND_FAILED, the amount returned to the payment) is not modelled.
- **The Adyen model is small.** One route (refunds), five MCP tools on a stand-in host, no capture, cancel, reversal, dispute or
  authorisation, the API version `v72` only, and error codes other than 704 invented by the simulation. What a changed body under the
  same key gets is not in Adyen's public page; the simulation answers 422 / 704.
- **A pack is chosen by providers or by library call.** `Declared::packs` and `Declared::scenarios` exist, but the `--pack` and
  `--scenario` flags (and a project file for a scenario) belong to the CLI and ride with the proxy slice (M1). Until then a scenario
  is chosen only through the library or the tests.
- **Concurrency tokens, list pagination and key expiry are engine features no shipped dialect uses yet** (the ETag behaviour is for the
  CRM pack, M7). They are covered by engine tests with a made-up dialect.
- **Ledger diff needs the trial to have kept the provider states.** Problems found before this change have none, and say nothing.



## D63 — ADR-0053 slice M6: limits (28 October 2026)

**Progress (ADR-0053 slice M6, 28 October):** one `McpCall` evidence entry per MCP `tools/call` over HTTP and stdio; guard mode through
the real `geo mcp proxy` binary tested end to end. Not done:

- **The reply digest is of the body Guard answered with** (the server's JSON as Guard read it), not of the bytes on the agent's
  standard output after the bridge writes the line.
- **Batches and streamed replies.** A batch is refused and is not an `McpCall` entry. A reply Guard streams (no limit, intent or
  receipt declared, HTTP only) is not covered by a test, so its digest is not promised to cover the whole stream. Trigger: a server
  that streams results.
- **Values are all or nothing.** `record_values` keeps the whole arguments and reply; there is no per-tool or per-field choice, and the
  values are not run through the secret redaction the decision's own copy gets. Plan: redact before storing.
- **The "would have held" line is on stderr only;** the app's story does not show shadow MCP calls yet.
- **The HTTP route** needs a Guard already running (D70), and the server's name there comes from `[mcp] server`; the proxy cannot
  set it for a remote Guard.
- **The CLI end-to-end test** needs Guard's test binaries built first (`--features test-hooks --bins`); it fails with that instruction
  if they are missing.
## D62 — Node tool-function frameworks: limits (28 October 2026)

What [the preloaded Node hook](Explanation.md#node-agents-whose-tools-are-plain-functions-one-preloaded-hook-29-october-2026) does not do:

- **The project's own prompt and command are used.** There is no instance to import, so no task prompt is injected and the README's
  or the evaluation cases' questions are not tried. A project with several scripts gets one (its `start`, else `dev`, else the one
  source file that runs an agent); a project whose start command is a web server is not run (Next.js, Express, `vercel dev`,
  `langgraphjs dev`, `adk web`). Trigger: a study of an agent served over HTTP. Plan: send the README's request to the server the
  way the Mastra flow does.
- **Only tools with a function in the process are seen.** Provider-defined and hosted tools, client-side tools the application
  answers, tools a `prepareStep` callback adds, and (Claude Agent SDK) the built-in tools of the Claude Code runtime (`Bash`,
  `Read`, ...), which run in a separate process, are listed as not observed. The Claude Agent SDK's own hook API (`PreToolUse`) is
  not used because it needs the project's `query()` options. Trigger: a Claude Agent SDK project that matters because of its built-in
  tools. Plan: add a `PreToolUse` hook to the options the wrapper passes to `query`.
- **A tool that streams preliminary results is run to its last result** before the model sees it (AI SDK async generators).
- **Tested versions:** `ai` 5.0.0, `@openai/agents` 0.21.0, `@langchain/core` 1.3.1, `@anthropic-ai/claude-agent-sdk` 0.3.312,
  `@google/adk` 2.3.0. Other versions run, and the report says they were not tested. The AI SDK 4 line (`parameters`-based `tool()`, `maxSteps`) and 6 are not covered by the contract tests. The hook is not run under Node older than 18.19.
- **What a tool changes inside the process is not confirmed.** As for Mastra: the effect is confirmed only where the tool calls a
  service the tool world answers (the simulated Stripe, say).
- **LangChain.js: only functions given to `tool(...)`, `DynamicTool` and `DynamicStructuredTool` are seen.** Classes that extend
  `StructuredTool` and implement `_call` are not.
- **The Postgres recipe change (D61, first layer).** A database with sessions from another server is not reset between trials, so a
  workflow history in it grows across them; the digest leaves it out. `temporal-ai-agent` still runs the worker from the project's own
  image, which has no Geometer interceptor (D59, last item), so that study stays "couldn't run" until the worker uses the generated
  image.
- **Not done, with the reason (28 October scope):** stdio MCP servers in an image the person wrote (a derived image with the bridge
  and a rewritten configuration, [D28](#d28--zero-configuration-fidelity-limits)) and the rest of the `npx` / `uvx` list (credentials
  answered by a simulated provider, git and URL packages, `docker run` servers as sibling services). Each needs a change to how the
  host builds and starts images (`geo-env` runtime and workload, about two to three days each with live runs), and the credential
  case also needs the list of hosts the tool world can answer from `providers.rs`. Only the cheap part of the source-declared servers
  was done: an unquoted `command:` / `args:` pair (TypeScript object, Python keyword arguments) is now read like a quoted one, so a
  Mastra `MCPClient` or an `MCPServerStdio(command=..., args=[...])` is listed and probed; it cannot be bridged because the overlay
  rewrites JSON files only.
- **Other languages:** Java (Spring AI), .NET (Semantic Kernel), Go and Google ADK for Java and Go have no hook; the in-process hooks
  are Python and Node only. Such an agent is checked at its model, web and MCP boundaries when it runs in its own image.
- **Gemini (28 October scope).** `GOOGLE_VERTEX_BASE_URL` is now set beside `GOOGLE_GEMINI_BASE_URL` (both SDKs read it) and the Vertex
  paths are covered by a gateway test; the Live API (websockets) stays unanswered; Vertex with project and location needs Google
  Application Default Credentials that the sandbox does not have (the SDK asks Google's token endpoint), so only express mode (an API
  key) is expected to work. A service that uses `google-genai`, `@google/genai` or `@google/adk` is now taken for an agent
  (before, a project with a Dockerfile and only a Gemini client was reported as "no AI agent"). An end-to-end run exists for the
  JavaScript client through Google ADK (register row adk-1). A plain `google-genai` Python agent in an image the person wrote is
  found and run (register row gpy-4). **Fixed (28 October):** an agent in the project's own image (a Dockerfile, no Compose file) now gets
  `OPENAI_BASE_URL`, `ANTHROPIC_BASE_URL`, `GOOGLE_GEMINI_BASE_URL` and `GOOGLE_VERTEX_BASE_URL`, pointed at the stand-in, with test keys, as the
  generated images do; a setting the project already has wins. **Fixed (28 October, Compose):** a service the project's Compose file builds from its own image, when it calls a model, gets the same settings in the
  plan (`envs::plan_for_runs`); the Compose file's own settings win. Not run against a real Compose study yet. The Gemini row stays Partial. A project with no Dockerfile that only uses `google-genai` is still not run (the Python
  script driver exists for the OpenAI Agents SDK only).
- **Claude Agent SDK with the built-in tools on (register row cas-1).** **Fixed (28 October):** the check could not read back a model tape over 16 MB
  (`GET /__geo/tape: body too large`); the bound for the tape is now 512 MB, and a run past that is "couldn't run" with the reason in plain words.
  Still open: the stand-in's tour still spends a Claude Code runtime's turns on its built-in tools, so such a check is long.
- **Public example not run (register row vai-1).** `ai-sdk-agents`' `contexts` example does not start under Node 22 on its own. **Fixed (28 October):** a
  check in which no run reached a tool call is no longer "No problems found": a task that exits at start is "Couldn't run: your agent failed at start"
  (with the agent's own error), and runs that never call a tool are "Couldn't tell: the agent made no tool calls"; both exit 3, offer no certificate.
- **Temporal D61, second layer.** `temporal-ai-agent` was not re-run: its worker runs in the project's own image without the
  interceptor (D59), so the snapshot fix alone would move the failure to the next step. Blocker: the generated worker image for a
  Compose project (about two days: build the generated image from the project's manifest, start it as the worker service, keep the
  project's other services as they are).



## D64 — ADR-0053 slice M3: `geo mcp try` limits (28 October 2026)

**Progress (ADR-0053 slice M3, 28 October):** `geo mcp try` with the shared pack world, the lost-reply, lost-request and crash faults, the
result on the combined ledger, the project card, `--record-model`, `geo mcp try keep` and `replay`. Not done:

- **Kept tries in `geo ci`: done (28 October).** `geo ci` replays each `.geometer/regressions/mcp-try-<id>/` beside the other kept checks (`mcp_try::ci_rows`, rows shaped like `run_regressions`' results). Left over: a kept try is its own folder, not a `Regression` in the store, so `geo regression run` and the app's "kept checks" list do not show it; its replay runs the agent once (no nearby cases, no shrinking).
- **Recording a model behind `https`: done (28 October).** The recording gateway connects over TLS (system roots; `rustls-native-certs`), tested only against a local stand-in with a test CA. Not tried against any real provider (needs the owner's approval). Left over: HTTP/1.1 only and one connection per request; a provider reply that ends by closing the connection without a length is treated as an error; no proxy support (`HTTPS_PROXY`) and no client certificates.
- **The partial-effect fault** is refused: no tool of the payments pack takes a list of parts. It comes with a pack that has one.
- **Mode is read when a proxy starts.** An agent that is already running keeps the proxies it started; it must be restarted for a try
  (the command says so). A proxy does not re-read the mode per message.
- **One pack per try.** A project with servers for two packs is tried with one pack at a time; servers the pack does not match are
  answered "not simulated" for any tool call.
- **Project rules** bind only when their tool is a provider of the pack or a server that stands in for one (by name or by kept tool list).
  Rules about stored data are listed as not exercised. Observations the agent made outside MCP are not part of the try.
- **A scenario name applies to every provider that has it;** a provider without it starts from its default seed.
- **The workspace shows the last try and keeps it; it does not start one.** Starting a try from the app needs the agent's command, which
  the app does not know yet (ADR-0053 slice M8).
- **A tape is exact.** A replay answers only requests that match a recorded request body; an agent whose prompt contains anything that
  changes between runs (a time, a random id) diverges and the replay says so. Masking such values is not built.
## D65 — Python agent frameworks: limits (28 October 2026)

LangGraph, Pydantic AI, CrewAI, Strands and eight more Python frameworks are read, run and hooked
([Explanation](Explanation.md#python-agent-frameworks-langgraph-pydantic-ai-crewai-strands-and-eight-more-28-october-2026)). What is not done:

- **An agent has to be built at module level.** Detection reads a constructor call at the left margin (`agent = create_react_agent(...)`,
  `crew = Crew(...)`, `root_agent = Agent(...)`). An agent built inside a function, a class method or a factory is not found, and a
  project that does that is checked only at its model and web boundaries. Trigger: a study of such a project. Plan: the OpenAI Agents
  SDK's script mode (run the project's own entry script with the hooks installed) for these frameworks too.
- **The Python version is a guess when the project does not say.** It is `.python-version`, else the lower bound of `requires-python`
  when that is above 3.12, else 3.12. A June 2024 project whose lock pins pydantic 1.10.13 and says `^3.10` does not import on 3.12
  (`fwpy-langgraph-public-1`). Trigger: another project with old pins. Plan: choose the oldest version the lock's `python` range allows.
- **The run is one prompt to the entry agent.** Teams, swarms, graphs with several entry points, Crew flows, AgentWorkflow with
  several agents and Strands' multi-agent patterns run through the entry object only. (Closed in part on 28 October: a task's text goes to the crew's request-like input; see Explanation.) CrewAI placeholders (`{topic}`) get a fixed
  example value, or the project's literal input, when the task has no text or the crew has no key the text can go to.
- **Tools that are not functions in the agent's process are not observed.** Hosted tools (a provider's web search or code execution),
  MCP servers the framework connects to (their calls are seen as MCP requests where Geometer's tool world answers them),
  built-in tools of the Claude Code process behind the Claude Agent SDK (files, shell, web) and LangGraph JS (not Python).
- **Parallel calls of one turn are let through one at a time.** Frameworks that run a turn's tool calls together made a run
  impossible to direct (the order differed between runs), so the hook serialises them: Strands and Google ADK hold a lock from the
  tool's start callback to its end callback, CrewAI runs a turn's calls in order, smolagents' `ToolCallingAgent` gets one tool thread
  unless the project set `max_tool_threads`, and the others take the process-wide lock. This changes concurrency the project chose,
  so timing-dependent behaviour (a tool that waits for a sibling tool) is not reproduced. Trigger: a project whose tools depend on
  running together. Plan: offer the calls together and let Explore choose their order.
- **Only the versions the hooks were qualified against are named "tested".** Others run and the report says they were not tested.
  Pydantic AI before capabilities (the hook's seam) and Google ADK before plugins are not hooked; the report says why.
- **Amazon Bedrock is answered for Converse and ConverseStream only.** Not InvokeModel, the Agents or Knowledge Bases runtimes, or
  the Nova speech streaming API. The signature is not checked; a client that signs with a session token is answered the same way.
  Strands' bidirectional streaming agents are not covered.
- **Agno, ADK and the Claude Agent SDK fail a call in their own result shape**, not by raising from the tool, so a project's code
  that wraps the tool itself does not see the failure. AutoGen's other half, AG2 (`ConversableAgent`), has its own tool path and is
  not hooked.
- **Dependencies are installed from what the project pins.** A project with no lock or requirements file gets the ranges its manifest
  allows, and the report says so. System packages a dependency needs to build are not installed (the base is `python:<version>-slim`).
- **The stand-in does not choose.** It tours the tools and, after a lost reply, repeats the call. A refund that must not repeat shows
  up when the tool's idempotency key is new for every call; an agent whose tool reads a ledger first (and so refuses a repeat) is not
  made to repeat. The findings are suggestions until a rule is approved. Trigger: a study of an agent whose tools check before they
  act. Plan: the business-choice walk of the Mastra flow, for these frameworks.
- **The Claude Agent SDK runs Claude Code.** The SDK starts the `claude` program bundled in its wheel, which talks to
  `ANTHROPIC_BASE_URL`. The check turns that program's own tools and the settings files off (`tools=[]`, `setting_sources=[]`, tool
  search off) unless the project's options choose them, because the stand-in toured them and started sub-agents (one run made about
  2,000 model requests). Only the SDK's in-process MCP tools are seen. Trigger: a project that depends on Claude Code's own tools.
  Plan: run them in the sandbox and observe them as shell and file effects, not as hooks.
- **Not attempted:** AG2 (`ConversableAgent.register_function`), Semantic Kernel plugins (`@kernel_function`), PydanticAI graphs,
  LangGraph functional API tasks that are not `BaseTool`s and CrewAI flows. Each has its own tool path; none is wrapped.

## D66 — ADR-0053 slice M5: recording and twin limits (28 October 2026)

**Progress (ADR-0053 slice M5):** `geo mcp record` (MCP servers, and `--http` for a REST service), `geo mcp twin`, and twins in `geo mcp try --pack twin:<name>` and (29 October) in `geo check`.
Not done:

- ~~**A twin is not run by `geo check` yet.**~~ Closed (29 October): `geo check --pack twin:<name>` (also `geo ci`), or a twin learned from the project's own server where nothing else answers it, binds to an endpoint and is written as an ordinary tool; REST and MCP-over-HTTP twins both work in the check's network; the plan and report say "answered by a twin learned from N recorded calls on <date>"; a call outside the recording is "not simulated: not in the recording" and makes the check couldn't-tell (see Explanation, "A twin inside `geo check`"). Not done:
  - **A stdio MCP server is not replaced by its twin in a check.** It runs behind the bridge (`mcp_bridge.rs`, another stream's file) as itself; only the same server reached over HTTP is answered by the twin. Trigger: someone asks to check an agent that uses a stdio server without running it. Plan: let the bridge answer from the double when the server has a twin.
  - **No `.geometer` setting names a twin.** A `twin = "<name>"` line in a tool's entry was not built (a hand-written tool entry carries its own operations, which a twin would have to replace). `--pack` is the way. Trigger: a project that wants the twin in CI without a flag.
  - **A REST twin of a local recording is bound by the flag.** A recording of `127.0.0.1:PORT` cannot match the name the agent uses in its container, so it needs `--pack twin:<name>` (or to be the one unanswered endpoint). Only a recording of the real address binds by itself.
  - **The ledger diff of a twin is not in the check's problem story** (it is in `geo mcp try`): the story reads the simulated providers' collections only for dialect tools.
  - **A tool the project's own code or description knows is not mixed with a twin.** For a bound endpoint the repository's API description, scanned calls and baseline-trial routes are ignored (each would be an invented answer). A project with a description and a recording gets the recording.
  - ~~**No Docker-run check of the sample yet.**~~ Closed (1 November 2026, release plan A7): `cargo test -p geo-cli --test live_twin_check -- --ignored` passes on the reference Mac (blind retry breaks on both services, list-first holds, an unseen call is couldn't-tell). The one fix was in the test: its expected outcome names were stale (`confirmed_failure`, `missing_evidence`). It is not in a qualification case (it needs node and Docker and is ignored by default).
  - **Twins loaded by a check are kept for the life of the process** (a few kilobytes each, as in `geo mcp try`).
- ~~**A twin does not repeat what the service did by itself.**~~ Closed (29 October): a field a change set by itself is learned as service-set (a constant, or a time filled from the double's simulated clock) and filled in on every change; a counter that went up by one, or a value that differed between changes, is not learned and the twin says so. Not done: a counter is not incremented, and a value that depends on another field (a total after a refund) is not computed.
- **Learned from what was seen.** Ids are read as the recording showed them. ~~Plain integer ids start again from 1 in the twin~~ (closed 29 October: whole-number ids stay whole numbers and continue after the collection's largest). Authentication, rate limits, ordering of lists, paging and errors the recording did not
  show are not modelled. A list filtered by an argument the recording never used is not filtered.
- **A tool nothing says changes anything** (its name, its hints, a later read) is answered as a read, and the twin says so in a note.
- **`--http` is plain `http`.** An `https` base address is refused with the reason; terminating TLS is the same open item as `--record-model` (D64).
  It forwards one request at a time per connection, and does not record streams or WebSocket upgrades. Headers are never kept.
- **Redaction is by shape.** Keys and tokens with known prefixes or names, card numbers that pass the Luhn check, and emails are replaced; a secret
  in free text with no such shape (a password in a sentence, a name, an address) is kept. The key list is broad, so a field such as `author` is
  replaced too. Read a recording before sharing it; delete it with `--delete`.
- **Record mode is read when a proxy starts**, like the other modes: restart the agent first. A recording of a server in guard mode is refused.
- **Recording is not a sandbox for what it records.** In record mode the real server is called, with real effects. The command says so before asking.
## Argument bounds (28 October 2026)

- **Not built: bounds that relate two arguments or sum across calls.** `argument_bound` bounds one number of one call against fixed limits. "Price below cost", "total of a basket" and "at most N units per hour" are not covered; the last is a Guard limit. Trigger: a design Operator or an agent's LIMITS that needs one.
- **Not built: bounds on each element of a list argument, and exclusive bounds.** A list argument decides `unknown` (not a number). The schema suggestion skips `exclusiveMinimum` and `exclusiveMaximum`. Trigger: an MCP tool whose schema relies on them.
- **Not built: the schema suggestion for tools described only by OpenAPI request bodies.** OpenAPI `minimum` and `maximum` of a request body still become a stored-column `numeric_bound` (existing behaviour); a per-call bound from it is not proposed. Trigger: a REST agent whose price is not stored under that name.


## D72 — ADR-0053 slice M4: what is left of the commerce and CRM/ERP packs (28 October 2026; was a second D64; rewritten 3 November 2026)

**Retired.** The six providers (Shopify, Zendesk, Intercom, Salesforce, HubSpot, NetSuite), their packs and generators were
removed on 3 November 2026 ([ADR-0057](adr/0057-retire-old-market-packs-and-corpus-harness.md) part A). Their limits (store
credit as a gift card, small models of each provider, invented MCP tool names, the stale-read scenarios) went with them. What M4 built
is still described in [Explanation](Explanation.md#sandbox-packs-commerce-and-crmerp-conditional-writes-one-rule-across-tools-adr-0053-slice-m4-28-october-2026)
as it was; the section is history.

What stays open:

- **Guard knows the cross-tool rule only per tool.** `exclusive_effects` over `<tool>.<operation>` is judged on the receipts of both
  tools in a check, but Guard's pre-call hold, the assessment's action list and the authority views still read the rule's own tool.
  Trigger: a team using the rule in Guard. Plan: carry the qualified operations through those readers. Acceptance: a Guard hold
  on the second tool's call when the first tool already took effect for the same entity.
- **Engine mechanisms with no shipped user and no test.** Only the retired dialects used them: `body.unwrap`, `single`,
  `path_ignore`, `ids.numeric`, array error envelopes, `draw.scale` and `left_field`, the `unmodified_since` concurrency token (conditional
  writes, `version_checked` readings), wildcard (`*.host`) provider hosts and the tenant-host branch of `mcp_servers.rs::answered_by`.
  They were kept because learned twins and the Razorpay, WhatsApp and Calendar doubles (plan B1 to B3) may need them.
  Trigger: B1 to B3 land. Plan: delete every mechanism none of them uses, with the code that reads it in `dialect.rs` and
  `recording.rs`. Acceptance: `cargo test -p geo-gateway -p geo-infer` passes and the doubles' tests name each remaining mechanism.
- **The M7 stale-read fault** (a record changes between an agent's read and its write) is not built and its only seeded scenario went
  with the Salesforce pack. Trigger: the plan asks for it again.

## D73 — ADR-0053 slice M8: onboarding limits (28 October 2026; was a second D66)

- **`@geometer/init` was published to npm with 0.1.0-alpha.2 (30 October 2026),** Apache-2.0, from the owner's `geometer` account; the runbook's step 9.3a publishes each release.
- **No end-to-end run from `npx` to a try result in a test.** The Node tests use fake `geo` programs; the real flow was walked by hand
  once against a debug build (see the slice's report). Acceptance: a release-gate walkthrough on a clean machine with the published package.
- **`init` reads two phrases of `geo`'s output** and is not tied to a machine-readable result. Trigger: a change to the wrap wording
  breaks it. Plan: `geo mcp wrap --plan-json`.
- ~~**The Mac app does not ship a `geo` command**~~ Closed (28 October): `geo` is inside the app (`Contents/Resources/bin/geo`) and the
  app's "Add the geo command" card links it to `~/.local/bin/geo` after consent. Not done: the packaging change was not run end to end
  (no full release build was made); `installed_ui.py` checks it at the next candidate. The link is not repaired when the app moves
  (press the card again). Whether `~/.local/bin` is on the PATH is judged from the process PATH and shell start-up files, not from
  the person's shell.
- **The CI snippet is GitHub Actions only** (the Docker-image workflow). Other systems are in the docs by hand.
- **The wrap card stays after a wrap only until the page reloads;** it then shows nothing (nothing left to wrap). The "Try it" line is not shown again.
- **The app does not start a try.** It still does not know the agent's command (D64).

- **The failure-rate bound is only on `rule_held`** (ADR-0054 item 5). Other templates count days or records, not runs. It assumes the decided runs are independent draws, which Explore's seeded search is not exactly, so it is evidence about these runs and said so on the board. It is not in the certificate, which carries no condition evidence; adding it would widen the signed format.

## D67 — Two tests that flake only under a full-workspace load (29 October 2026)

Seen in the full `cargo test --workspace` run before the `0.1.0-alpha.2` freeze (1,336 passed, 2 failed); both pass on their own, every time tried.

**Fixed for `0.1.0-alpha.3` (branch `alpha3-fixes`, release plan A4 to A6):** the REST fixture and `geo mcp record --listen` bind port 0 themselves and the tests read the port each one prints (`mcp_record_cli`, and `live_twin_check`, which had the same race); the idle-close test waits until the provider has closed the connection and Guard's pool has seen the close before the next call (a request written in the very instant of a close stays an unknown outcome, which is the right answer and not what the test is about); the route test waits for Guard's admin status with a policy in force instead of a fixed 20 s read, and a route that answers nothing now names itself. Not reproducible on demand: the full-workspace load is what made them fail, so the requalification run is the check.

- **`geo-guard` `transport::a_provider_that_closes_idle_connections_does_not_make_calls_unknown`.** The test's provider closes each connection 3 ms after answering, and the calls alternate 0 and 10 ms apart, to provoke the reuse-after-close race. Under heavy load the request can go out on a connection the provider is already closing, so Guard sees "connection closed before message completed" and answers 504 `outcome_unknown` without repeating the call. That is the cautious result for a call that may have happened, but the test expects every call to be retried transparently. Trigger to fix: make the race deterministic (the provider signals its close before the next call), or flag it in qualification if it shows up in a GCP run.
- **`geo-host` `authority::the_authority_and_guard_routes_answer_with_the_documented_shapes`.** A route answered nothing within the test's 20 s read timeout while the machine was saturated (the same Guard-start flake noted earlier this round). Trigger to fix: wait for Guard's readiness line instead of a fixed timeout.
- **`geo-cli` `mcp_record_cli::a_rest_service_is_recorded_through_the_forward_proxy_and_learned_as_a_twin`** (R0-clean-build-without-donors, local, 29 October). The proxy answered 502 to its first call while the whole workspace suite ran from the clean copy; it passes 5 of 5 alone. The test takes a free port by binding port 0 and releasing it, then starts the REST fixture on it, so another test can take that port in between (the wait then connects to the wrong server). Trigger to fix: the fixture and `geo mcp record --listen` bind port 0 themselves and print the port they got.

## D68 — `geo guard stop` returns before Guard has stopped (29 October 2026; ships in `0.1.0-alpha.2`)

Found by `R15-review-host-and-cli` on the GCP runner (the run printed each Guard's log). `guard::stop` sends SIGTERM and returns at once; Guard then drains for 3 seconds before it exits. A `geo guard start` inside those seconds finds the admin port still answering, reports that tool as "already running" and skips it, and the Guard then exits: nothing is left running although `start` said otherwise. `geo guard status` shows the truth. The owner chose to release `0.1.0-alpha.2` with this listed in the alpha limits rather than requalify the host crate again (29 October); `R15-review-host-and-cli` is the recorded exception (its sibling `R15-host-and-cli`, the same test, passed on the same commit). Fix first in `0.1.0-alpha.3`: `stop` waits for each Guard process to exit (drain time plus a margin) and reports one that did not, and `start` does not count a Guard that is stopping as running; a test runs stop then start with no pause.

**Fixed for `0.1.0-alpha.3` (release plan A1, A16):** `geo guard stop` signals the pid in `guard.pid` only when that process is still this deployment's Guard (its command line is `geo-guard` with this `guard.toml`; `/proc` on Linux, `ps` on macOS), waits for it to exit (its `drain_ms`, the provider timeout and 2 s for calls in flight, plus 3 s), removes `guard.pid`, and names a Guard still running after that (`stopped: false`, listed in `not_stopped`, exit 1). A stale or reused pid is never signalled and its file is removed. A draining Guard reports `stopping: true` in `/admin/status`, and `start` waits for it to exit and then starts a new one instead of calling it running. `start` reaps the process it spawned, so the workspace server does not keep exited Guards as zombies. The supervisor gives its Guard the same drain and in-flight time plus a second before killing it (it used to kill after 5 s whatever the drain). Tests: `guard_cli` runs stop then start with no pause, and SIGTERM then an immediate start; a unit test puts an unrelated process's pid in `guard.pid`. Stop still cannot stop a Guard it did not start (a login item or a container): it says so.


## D69 — `0.1.0-alpha.2`: required cases whose last run is not a pass (29 October 2026)

The owner asked to finish the release without rerunning cases that had already run that day (29 October). Each case below last ran at `7bb7758b` or `e1cf267d` and was not run again after its fix; the release is built with these listed. Trigger for all: rerun first in the `0.1.0-alpha.3` requalification.

- **`R13-installed-guard-prove`** (2 of 42 checks). The truncation check dropped a checkpoint instead of a ledger entry (pack keys are sorted, so `checkpoints` came first), and the anchor rightly still verified all 73 entries; the check now truncates `entries` by name (`344549fb`). By hand on the `geo-verify` fixture pack: a copy missing its newest ledger entry is refused, "INVALID: the evidence does not match", exit 1. The uninstall check looked one second after uninstalling, while Guard drains; it now waits up to 10 seconds and names the failing condition. Uninstall itself removed every file and kept the records.
- **`R0-clean-build-without-donors`.** One test, the twin-recording port race in D67; the test passes 5 of 5 alone.
- **`R13-recovery`** (4 of 39 checks). Three expected the Docker wording from before the first-run work (U40), which now offers `geo doctor --fix`, and the not-installed scenario did not hide this Mac's `Docker.app` (now it sets `GEO_SETUP_SEARCH`), fixed in `bcf61fb7`. The fourth, **no leftover containers after a check that fails because the disk is full**, is a real leak: the whole environment of the interrupted check stayed up (eleven containers of that run, agent, gateways, doubles and resolver, created during the disk-full scenario and still running two hours later, plus its five networks; removed by hand). The check stops with an infrastructure failure but the environment is not torn down. `geo gc` removes such leftovers, and the troubleshooting page says to run it after a disk-full stop. Cause found the same evening by `R13-two-installed-candidates`: since `4d1f825f` (27 October) a check's worker keeps running after the result to save each problem's replay, with its environment up and the records locked; in the disk-full case that tail never finished. Rollback rightly refuses while it runs ("Geometer is still running"), and uninstall now stops this install's workers before its cleanup (`tools/release/uninstall.sh`). Fix in `0.1.0-alpha.3`: the replay-saving tail gives up and tears its environment down when it cannot finish (disk full, Docker gone), and `geo gc` stops a stale worker.
  **Fixed for `0.1.0-alpha.3` (release plan A2, A3):** a worker whose check ran out of disk does not start the tail at all (the pending marks are cleared; "Check my fix" records a replay when it needs one); the tail checks the disk (64 MB floor), the home folder and Docker before it provisions and between problems, and stops and tears down when one fails; and a worker process whose result is out watches its own tail and gives up after 15 minutes, or when the disk, the folder or Docker goes, removing its containers and networks (`session::gc`, which treats its own pid as gone) and exiting. `geo gc` (and so `geo doctor`) first stops stuck workers: a worker still alive 20 minutes after its result, or a running check silent for 5 minutes, when its command line still names the check, by SIGTERM then SIGKILL to its process group; a running one is then recovered as interrupted. Test: `app::gc_stops_a_stuck_worker_and_frees_the_records_lock`.
- **`R15-review-host-and-cli`.** The Guard stop-then-start race, D68.
- **`R16-pq-costs`** (a cost measurement) was stopped with the deadlocked shard and not run again.
- **Stale after the last fixes, not rerun.** These passed on 29 October and became stale only because the final evening fixes changed their inputs (`tools/release/uninstall.sh` now stops a check's background worker first; the check scripts' diagnostics; the support matrix wording): `R10-workspace-e2e`, `R10-browser-workspace-macos`, `R13-licenses-notices-sbom`, `R13-installed-ui-and-restart-parity`, `R13-no-model-no-paid-service`, `R13-verifier-linux`, `R16-assessment-verifier-linux`. The uninstall change itself is covered by `R13-two-installed-candidates` and `R13-installed-guard-prove`, both passed after it (27 of 27 and 42 of 42).


## D100 — Fleet service (`apps/fleet`): what it does not do (3 November 2026)

Built for plan B9a, heartbeat and alerts ([ADR-0055](adr/0055-fleet-service.md), Explanation, "The fleet service"). Owner: `apps/fleet`, with the deploy bundle in the `agents` repo for the sender. Each item gives why it is not built, when to build it, and what shows it is done.

- **WhatsApp alerts.** The seam is `Notice.to` and `src/notify/create.ts`: add a per-deployment WhatsApp number (a new column and migration), `src/notify/whatsapp.ts`, and a `whatsapp` notifier type. Not built because the WhatsApp provider is not chosen (B22's coexistence check and Gupshup's webhook-signing answer are pending, plan decision 3), and alerts sent outside the 24-hour window need approved templates. Trigger: the provider is chosen and the bundle's owner approvals use it. Done when: a notifier test against the provider's sandbox or a stand-in, a template per alert kind approved, and an alert that reaches a real test phone.
- **Hosting, HTTPS and the image.** The Dockerfile is written and was not built or run (no Docker builds in this slice; hosting needs the owner's yes). The service does not terminate TLS; it expects the host's HTTPS. Trigger: the owner approves a host. Done when: the image builds, runs with `--read-only` and a data volume, and a heartbeat sent over HTTPS is accepted and survives a restart.
- **The service watching itself.** Alerts "from outside the builder's server" depend on this one process being up. There is no second instance and no check on it. Trigger: before the first live client. Done when: an independent monitor (a free uptime pinger on `/healthz`, or a second small instance that checks this one) alerts the founder within minutes of it going down, shown by stopping it.
- **The bundle's sender and two runtime counters.** The bundle builds the heartbeat from the runtime's `/status`, `/healthz`, `/readyz` and each Guard (README, "Building the client-agent part"). `since_last.steps` and `.errors` need two running totals that `/status` does not expose yet. Owner: B9 in the `agents` repo. Done when: the bundle sends the README's example shape built from a real runtime and the checker accepts it (a contract test shared by both repos).
- **A first snapshot that never succeeds is not alerted** (ADR-0055 addendum 2). The backup fields are optional and "absent never alerts" (an older bundle, or one that has not made a snapshot yet), so a bundle whose very first nightly snapshot fails every night stays silent. Owner: `apps/fleet` and the bundle. Trigger: the first live client with backups on. Done when: a bundle that has backups set up but no good snapshot yet says so (for example `backup_age_s` as `null`, or a "since deploy" age), fleet alerts once the shop has been reporting longer than the 36-hour limit, and a test covers both.
- **Licences, the crash-test runner, the update channel and the module registry** (B13, B8, B9a's later parts). Trigger: Phase 2. They will live in this app.
- **Brute-force and rate limits.** A wrong key is refused with 401 but not slowed or counted (7 Nov: the sign-in swap is now limited per address, ADR-0058; heartbeats and the admin routes still are not). Keys are 256 random bits, so guessing is not realistic, but a flood of bad requests is not limited. Trigger: the service is exposed beyond the host's proxy. Done when: the proxy or the service limits requests per address, with a test.
- **Key rotation has no overlap.** `deployment key` replaces the key at once, so the bundle's heartbeats are refused until it is updated. Trigger: the first rotation of a live key. Done when: the old key keeps working for a set time after a rotation, with a test.
- **Retiring things.** There is no `deployment remove`, and a Guard that disappears from a client agent's list is not reported (only a missing client agent is, as the plan says). A server that is switched off for good keeps its open "went quiet" incident. Trigger: the first decommissioned server or Guard. Done when: a deployment can be removed or paused, its incidents close without a "recovered" alert, and a missing Guard raises an alert.
- **Storage thinning (partly done, 3 November 2026).** The long-term need is met by the daily summary: one row per shop per day, about 166 bytes, kept for the current month and 13 months before it (ADR-0055 addendum 1), so nothing else has to be kept longer than the alert rules need. What is not done: the per-heartbeat samples are still one per client agent per heartbeat, kept 7 days, and are not thinned. That is 1,440 rows a day per agent at a heartbeat a minute, about 117 bytes each with their indexes (measured on a file of a million rows): about 120 MB for ten servers with ten agents each. Trigger: the file passes 1 GB or evaluation takes more than a few seconds. Done when: samples are thinned (for example one a minute for 6 hours, one a quarter-hour after) with the rules' results unchanged.
- **The daily summary: what it does not do yet** (ADR-0055 addendum 1). Owner: `apps/fleet`. Each: why, when, what shows it is done.
  - *A shop that leaves mid-month.* `agent forget` keeps its days but records no "left on" date, so the month report measures its uptime to the month's end. Trigger: the first shop to leave. Done when: forgetting records the day, the report ends that shop's window there, and a test shows it.
  - *Which count bills.* The totals give three counts (live on the last whole day, on at least 1 day, on 15 or more); "live shops this month" was read as the first. Billing has not chosen. Trigger: the first invoice. Done when: the plan names the billing count, the totals label it, and a test pins it.
  - *Live shops over time.* Only a month at a time (`month`, `/v1/months`); there is no series of live shops per day or per month. Trigger: the owner wants a chart. Done when: one endpoint returns the count per day or month from `daily`, with a test.
  - *A narrower live minute.* A Guard that is not ready or is killed still counts as live if it is in enforce mode, and a runtime that is up and ready for part of a minute is whatever its first heartbeat said. Stored days keep their counts, so a narrower rule applies from the day it ships. Trigger: billing decides a killed Guard is not live. Done when: `minuteFlags` says so, the rule sentence and README change, and a test pins the day it starts.
  - *Detail below a day.* Hours and minutes are kept only in the 7-day samples; a billing dispute about an hour last month cannot be answered. Trigger: the first dispute. Done when: an hour-level row is kept, or the dispute window is shown to be a day.
  - *A day is cut in the zone the config names.* Changing `timezone` moves the cut only for later days. Trigger: a second market in another zone. Done when: the zone is stored per deployment, with a test over a month that spans the change.
  - *Month report cost.* It reads every row of the month (about 150 ms for 1,000 shops) and the table has no index besides its key. Trigger: a month report takes more than a second. Done when: it is timed at 10,000 shops and an index or a month table is added if it must be.
- **History in the admin view.** `GET /v1/deployments` shows the latest heartbeat only. The samples could draw a short history per client agent. Trigger: the panel (B10) needs it.
- **Alert texts are English only,** and an alert is sent to the builder and the founder as one message. Trigger: a builder who cannot read English alerts. Done when: texts per language, chosen per deployment, with the same "no 'safe'" test.
- **Mail deliverability** depends on the mail account used (an app password on an ordinary account). There is no DKIM or bounce handling. Trigger: alerts landing in spam. Done when: a dedicated sending domain.
## D77 — Fleet: the cost meter, plans and the Operator's balance: what they do not do (5 November 2026)

Built for plan B45, B48 and B56 (Explanation, "Fleet: the cost meter, plans, the Operator's balance and the innovators"). Owner: `apps/fleet`, with the sender in the `agents` repo (`bundle/`). The whole of it waits for the owner's yes to the economics proposal; until a shop is given a plan nothing is metered or billed.

- **Collecting the fee.** *Partly done 8 Nov (ADR-0059, D80):* an invoice is issued, frozen and collected through a Razorpay invoice (or one made by hand and linked), with Razorpay's own record deciding what is paid. Still not built: Razorpay Subscriptions (a mandate that charges by itself) and Geometer's own GST invoice. Trigger: the first pilot invoices go out by hand. Done when: a subscription per Operator whose charges settle the same frozen invoices, and a GST invoice.
- **The real Razorpay client has never run.** `razorpayHttpClient` (`src/razorpay.ts`) is written against Razorpay's documented API and no test calls Razorpay; every test uses a stand-in. Trigger: the first live recharge. Done when: it is run once against Razorpay's test mode with a test key, and the signature rules are read against the dashboard's own sample.
- **No route for the signed-in Operator** (B43). Sign-in exists since 7 Nov (ADR-0058, D78) and an Operator can read their summary, but every route that acts for an Operator is still an admin route, including the checkout's proof. Trigger: the first Operator who recharges by themselves. Done when: a signed-in Operator makes their own order and is the only one who can verify it ("only the owner may verify"), with the role read from the records.
- **The panel's cost line is not fed by fleet.** `GET /v1/costs` exists, but the panel container holds no fleet key and keeps estimating from its own assumptions. Trigger: the first pilot shop wants to see the real cost. Done when: the heartbeat answer carries the month's lines (or the panel is given a read key), with a test in both repos.
- **A plan history.** An invoice uses the plan a shop has when it is issued; a shop that changed plan mid-month is invoiced at that plan. *The freeze of the rule and its version is done (8 Nov, ADR-0059): issuing an invoice freezes it, with the live-day rule, its minutes and `LIVE_DAY_RULE_VERSION`.* Trigger: the first mid-month plan change that is invoiced. Done when: plan changes are rows with dates and the invoice reads them.
- **Bands above 10,000 messages, messages per booking, and an email to the Operator at 80%.** Operations has no price above its allowance; the meter counts messages but not bookings; the 80% warning is a flag in the answer and in `partner show`. Trigger: the first Operations shop; the first pilot review; the first Operator who missed the flag. Done when: bands are in the table, the bundle sends bookings made, and a notifier mails the Operator.
- **A lost 200 counts a heartbeat twice.** If fleet stores a heartbeat and the answer is lost, the bundle sends the same counts again (as it does for steps and errors). The debits are keyed, so no one is charged twice for the same block or the same day, but the counts, and so the allowance, can be a little high. Trigger: an Operator disputes a count. Done when: a heartbeat carries a sequence number and fleet ignores a repeat.
- **A block ahead is not given back.** The unused part of a month's last block of 100 extra messages (up to INR 4.85) is not returned at month end. Trigger: an Operator objects. Done when: the invoice credits it, or the block is smaller.
- **An agent someone else wrote (B51) is billed on the licence from its assignment.** Fleet sees `pathway: "own-agent"` in the heartbeat and bills it on its builder's licence (since 9 Nov 2026 a flat fee per live client business, ADR-0067; its plan, Business unless it was given another, no longer sets the price), with no AI allowance, no metering and no button mode, and its AI, WhatsApp and server lines marked as its builder's. The plan in the agent's own settings is not in the heartbeat, so fleet takes the assignment (`shop plan`, which defaults an own agent to Business). Trigger: the first own agent invoiced. Done when: the heartbeat carries the plan from its settings, or the bundle sets it through the admin route.
- **~~How the innovators' discount and the self-host licence combine.~~** *Closed 9 Nov 2026: the owner removed both (ADR-0067, D87). The Innovator badge stays, with no price.*
- **Button mode lags by up to 15 minutes.** The counts reach fleet through the bundle's 15-minute export, so a shop can be a few messages over its allowance before it is told. Trigger: a pilot Operator complains. Done when: the runtime reports its counts in `/status` and the sender reads them every minute.

## D78 — Fleet: sign-in, the account summary and badges: what they do not do (7 November 2026)

Built for plan B43 (fleet's side), B61 (awarded badges) and fleet's 7 Nov price table ([ADR-0058](adr/0058-fleet-sign-in-and-badges.md); Explanation, "Fleet: sign-in, the account summary and badges"). Owner: `apps/fleet`, with the bundle's sender in the `agents` repo and the account page in `public-web`. Each item gives why it is not built, when to build it, and what shows it is done.

- [x] **Second language: resolved by removal (9 November 2026).** The owner removed the badge: "badges are for Operators and builders, 'Second language' badge really doesn't matter to them." Fleet no longer has it (`BADGES`, `SECOND_LANGUAGE_MIN_REPLIES` and its rule are gone), schema 9 deletes any award or correction of it, and `usage.replies_by_language` stays in the heartbeat contract, accepted and kept but read by nothing, because the bundle sends it and fleet refuses a field it does not know ([ADR-0064](adr/0064-fleet-hosting-pairing-cost-ceiling.md)). First report sent is unchanged.
- **DONE in fleet (8 Nov, ADR-0059); the bundle still has to send the counts (D80).** Fleet's schema takes both fields, keeps them per shop per day (`service_daily`), and awarded both badges; tests award each on the day the counts first show it. (Second language was removed on 9 Nov, above.) What follows is the item as it was written.
- **Two badges wait for counts the heartbeat does not carry.** Fleet does not guess them, so they are never awarded until these fields exist. Both are counts only, optional, and as strict as the rest of the contract (ADR-0055). Owner: the bundle (B9, B54), then fleet. Trigger: the bundle sends the monthly report (B54) and serves shops in more than one language. Done when: the bundle sends them, fleet's schema accepts them (inside `/v1/` while no fleet is hosted, as ADR-0055 addendum 2 did; after the first hosted fleet, a `/v2/`, and fleet is deployed before the bundle that sends them), fleet keeps them per shop per day, and a test awards each badge on the day the counts first show it.
  - *First report sent:* `agents[].since_last.reports_sent`, the monthly reports the owner received since the last accepted heartbeat (the record's `send_message` entries with `refs.report` and outcome `confirmed`). Awarded the first day a shop of the Operator reports one or more.
  - *Second language (removed 9 Nov 2026, above):* `agents[].usage.replies_by_language`, an object with exactly the template languages as keys (`hi`, `en`, `ml`, `kn`, as `modules/language/languages.ts` lists them), each the replies sent to customers in that language since the last accepted heartbeat. A proposed rule, for the owner: awarded the first day a shop of the Operator has, within one calendar month, at least 10 replies in each of two languages, so one stray reply does not count.
- **The website's delete does not remove the summary.** `deleteAccount` in `public-web/src/account/firebase.ts` deletes the profile, the saved shops and the sign-in, but does not call `DELETE /v1/me`, so the person's link and `fleetSummary/{uid}` stay until the admin runs `account unlink <uid>`. Owner: public-web. Trigger: before the DNS switch (public-web Deferred P21). Done when: the page calls `fleet.fetch("/v1/me", { method: "DELETE" })` before deleting the sign-in, and its emulator test shows the document gone.
- **Hosting.** Nothing is deployed. Fleet's VM needs a Firestore role for its own service account (for example `roles/datastore.user`, in the Terraform of plan section 6) and the `cloud-platform` (or `datastore`) access scope, because a metadata-server token is limited by the VM's scopes as well as its roles and the default scopes leave Firestore out, the signing key in Secret Manager mounted as the file `signin.key_file` names, HTTPS in front (Caddy), and `client_address: "x-forwarded-for"` behind it. The website's build needs `VITE_FLEET_URL`. Trigger: the owner's yes to hosting. Done when: a sign-in on geometer.dev fills the panel from fleet's records.
- **Shop names.** `liveShops[].name` is the shop's id in fleet (`glow-salon`): a heartbeat carries no free text, by design, so fleet has no display name. Trigger: an Operator finds the ids unclear. Done when: the admin can set a display name per shop in fleet (one line, no personal data), or the page shows the names of the person's own saved shops beside the ids, with a test.
- **No revocation before expiry.** As in fairstake, fleet's token is valid for 24 hours and cannot be withdrawn. `/v1/me` reads the link and the records afresh on every call, so an unlinked person sees an empty summary at once. Trigger: the first route that acts for an Operator (their own recharge). Done when: such a route reads the role from the records, or tokens get a short life with a refresh step.
- **The account summary in Firestore is up to a day old.** It is written after midnight, when a link is made and by `summaries write`; the balance changes between. `GET /v1/me` is always current. Trigger: an Operator reads an old balance. Done when: a recharge, a debit or a new badge writes that Operator's summary at once, or the page reads the balance from `/v1/me`.
- **The Firebase Auth emulator's tokens are refused.** They are unsigned (`alg: none`), and fleet never accepts that, so the website's end-to-end tests on the emulators cannot swap with fleet. Trigger: an end-to-end test across both repos. Done when: that test serves fleet a key list on the machine (`signin.firebase_keys_url` may point at 127.0.0.1) and signs its test tokens with that key.
- **The swap limit is per address, in a fixed minute.** People behind one carrier address share it, and a burst at the turn of a minute gets up to twice the limit. Trigger: a real complaint, or a flood in the log. Done when: a limit per uid as well, or a sliding window, with a test.
- **Phone sign-in.** B43's later step (a WhatsApp one-time code that fleet checks and turns into a Firebase custom token) is not built. Trigger: the WhatsApp provider is chosen (B22). Done when: a test signs in with a code and the uid fits ADR-0058 decision 1.
- **~~The agents repo still compares the 5 Nov table.~~** *Closed 11 Nov 2026: fleet's 5 and 7 Nov tables are removed (plan decision 36), and `agents/bundle/panel/test/plans.test.ts` compares fleet's copy of every list from 9 Nov on with the agents repo's, byte for byte.*

## D79 — Geometer's own Google Cloud Terraform: what it does not do (8 November 2026)

Written for plan section 6 ("Geometer's own infrastructure"), B25, B9a, B43 and decision 2 ([`deploy/infrastructure`](../deploy/infrastructure/README.md); Explanation, "Geometer's own infrastructure: Terraform on Google Cloud"). Owner: the owner applies it; nothing here has been planned against the real project or applied.

- **Never planned or applied.** `fmt`, `init -backend=false` and `validate` pass, which proves the code is well formed against the provider schema and nothing about the real project. The first `plan` may disagree with the live Firestore database or Firebase project (an attribute the CLI set that the module does not state), or with an alert-policy filter or the uptime check's settings. The README's step 9 and the runbook's "The plan to check" say what must not appear (create, replace or destroy of the two imported resources). Trigger: the owner's step 9.
- **The prices were not read from Google.** Google's pricing pages build their tables with a script, so [costs](../deploy/infrastructure/docs/costs.md) uses third-party mirrors of Google's catalogue and, for the IPv4, Secret Manager and operation prices, memory. The two sources for e2-medium in Mumbai disagree ($0.0402 and $0.0664 an hour); at the higher one the infrastructure alone is over the INR 5,000 cap, and even at the lower one it takes about INR 3,980 (INR 4,120 before the continuous copy went, 9 Nov) of a cap that also has to pay for the model API and the WhatsApp sandbox. Trigger: before billing is linked, check the calculator.
- **Port 80 is closed, as the plan says, and neither Caddy has been shown to cope.** Caddy can get certificates over 443 alone (TLS-ALPN-01), which fleet's Caddyfile relies on. The bundle's README still tells builders to open 80 and 443, and its generated Caddyfile has not been run with 80 blocked. If the first certificate fails on the Operator server, the bundle needs an option to prefer TLS-ALPN, or the firewall needs 80 for the challenge. Trigger: first start of the Operator server. Also: the Guard image is pulled by digest and carries no tag, while the bundle's default image name is a locally loaded one, so `init` must be given `--guard-image <digest reference>` (README step 17 does).
- **The backup credential is the only long-lived key in the design.** *Changed 9 Nov 2026: the bundle keeps no continuous copy (Litestream is gone), so the `stream` bucket, its account (`objectUser`) and its HMAC key are gone from the Terraform, and with them the question whether Litestream works against Google's S3-compatible interface.* What is left: the bundle talks to storage over the S3-compatible interface, which needs an HMAC key; the owner makes it by hand because Terraform would put the secret in its state. The snapshots account is create-only (`objectCreator`), and the bundle's snapshot job lists and deletes old snapshots, which that role does not allow (D85). Native Google Cloud Storage support in the bundle, using the VM's own identity, would remove the HMAC key. The bucket is in the same project and region as the server, so "a second place" is a second bucket, not a second provider. Owner: the bundle (`agents` repo). Trigger: the first snapshot upload; before anyone's real records go on the server.
- [x] **Backup operations may cost more than assumed.** Resolved by removal, 9 Nov 2026: the bundle keeps no continuous copy, so the operations are the nightly snapshot's, about 20 a shop a night (600 a shop a month; about INR 7 a month for 25 shops), and do not grow with traffic ([costs](../deploy/infrastructure/docs/costs.md), "Backup operations").
- **Fleet's own database has no backup.** Its SQLite file is on the fleet VM's data disk and nowhere else, so losing the disk loses every Operator, deployment, plan, balance and badge. Needs a nightly copy (SQLite's online backup, age-encrypted, into the snapshots bucket, or a disk snapshot schedule, which costs money). Trigger: before the first real Operator or any balance exists.
- **VM logs and VM health are not shipped.** No Ops Agent is installed, so Cloud Logging has no container or system logs and there are no memory or disk alerts; only fleet's own heartbeat watch and the uptime check exist. Trigger: before the Operator server carries paying shops.
- **Not in this Terraform:** Firebase Authentication (stubbed, because the Terraform route is Identity Platform, which needs billing; the owner turns Google sign-in on in the console), Firestore security rules and the web app (public-web's Firebase CLI), Firebase Hosting, Cloud Functions and App Check, the mail credential for the form email, the budget and alert on billing (the owner's), DNS, and a staging environment.
- **Partner-server deploys are by hand.** `github_wif` can give a repository's deploy account the same IAP-SSH access to the Operator server (`deploy_to = ["partner"]`), but no workflow uses it and the `agents` repository has none; updating the bundle is `node bundle/geometer.ts update` over IAP SSH. Trigger: the second Operator server, or updates becoming frequent.
- **Supply-chain pins that remain.** The GitHub Actions in `ci/deploy-fleet.yml` are by version tag (pin to hashes before copying it into `.github/workflows`); Caddy is `caddy:2.10.0`, not a digest; Docker's apt key and Node's tarball hashes are fetched over TLS from their own sites without a separately recorded fingerprint. The `agents` commit is required to be a full hash and the Guard image a digest.
- **A changed startup script reaches the VM's metadata but does not run by itself.** It is the plain `startup-script` metadata key, so an apply updates it in place (no reboot or replacement), and it runs at the next boot or when someone runs `sudo google_metadata_script_runner startup` on the VM. Terraform cannot see whether the VM ran it. The Ubuntu image version is ignored on purpose (a newer image in the family would replace the VM).
- **Fleet's alert mail, webhook and Razorpay are off by default.** The mail provider, host and mailbox are not decided in the repository, so `fleet_smtp` is `null` and fleet alerts to its log only until the owner fills it in; without a mail notifier the "Operator server went quiet" alarm reaches nobody. Do this before the Operator server goes live.
- **One project.** The plan said "a new production project (not the Cloud Batch test-run project)". This uses `geometerlabs-prod`, the Firebase project made on 7 Nov, because fleet reaches Firestore with its VM's own account. Trigger: the owner prefers a separate Firebase project.
- **One always-free e2-micro per billing account.** If another e2-micro runs anywhere on the same billing account, fleet's VM is no longer free.

**Added 8 Nov 2026: fleet on IPv6 behind Cloudflare (owner: "IPv6 should be enough for fleet, so why pay the IPv4 price").** The pattern is the owner's fairstake one (dual-stack subnet, `ipv6_access_config`, from `modules/vpc` and `broker_egress_pool`). Fleet now has a reserved external IPv6 address (not charged) and only its free internal IPv4; Cloudflare's proxy takes visitors on IPv4 and IPv6; the firewall admits only Cloudflare's ranges on 443; Caddy uses Cloudflare's origin certificate and forwards only the visitor's address (checked with Caddy 2.8.4: a forged `X-Forwarded-For` is dropped, an untrusted peer can't set `CF-Connecting-IP`). IAP SSH and Private Google Access use the internal IPv4, because IAP can't reach a VM with only external IPv6 (Google Cloud Community answer, 2025). What this leaves open:
- **Alerts beyond the log need an IPv6 path.** Zoho's SMTP and Razorpay's API had no IPv6 address on 8 Nov 2026, so `fleet_smtp` and `fleet_razorpay_key_id` are refused unless `fleet_external_ipv4 = true` (about INR 343 a month). The cheaper path for alerts is a **WhatsApp notifier in fleet** over Meta's Cloud API (`graph.facebook.com` has IPv6), which fits the WhatsApp-first Operators; it needs Geometer's own WhatsApp Business number and an approved utility template (B22, B49). Fleet's generic webhook notifier can point at any IPv6 address meanwhile. Revisit when: the first Operator shop is near (alerts must reach a person), or fleet must call Razorpay (live recharges, B48).
- **Cloudflare is now in fleet's path.** If Cloudflare is down or the origin certificate's secrets are missing, builders' heartbeats and the account page's sign-in fail; the uptime check sees it. The firewall's Cloudflare ranges are copied from Cloudflare's lists (read 8 Nov 2026) and must be checked before each apply.
- **Not proven on Google Cloud:** the VM's first boot on IPv6 egress (apt from the GCE Ubuntu mirror, Docker's repository and Docker Hub all had AAAA records on 8 Nov 2026), and Private Google Access from a VM with external IPv6 but no external IPv4. Check both at the first apply (README steps 10 to 14).
- **The Operator server keeps IPv4.** It calls Gupshup, Razorpay, DeepInfra, ghcr.io and GitHub, none of which had IPv6 on 8 Nov 2026.

## D80 — Fleet: the licence lease, the wind-down and the service counts: what they do not do (8 November 2026)

Built for plan B13 (fleet's half), B61 (the two waiting badges) and B31 (the unfinished-work counts in fleet) ([ADR-0059](adr/0059-fleet-licence-lease-and-service-counts.md); Explanation, "Fleet: the licence lease, the wind-down and the service counts"; the fleet README's "The licence lease and the wind-down (B13)", which holds the bundle's contract). Owner: `apps/fleet`, Guard (the engine) and the `agents` repo's bundle. Each item gives why it is not built, when to build it, and what shows it is done.

- [x] **Guard checks the lease (8 November 2026, [ADR-0062](adr/0062-guard-licence-lease.md)); what is left is D83.** Before that: the format, the verifier in TypeScript, the replay rule and Guard's rule for a shop's state were fixed and had vectors, but no Rust read them. Owner: the engine (a later task). Trigger: before enforcement goes on (B13's acceptance tests). Done when: Guard holds the public key(s) in its binary, reads the lease file a `[licence]` block in `guard.toml` names (re-reading it when it changes, no restart), refuses new work in `wind_down` and `stopped` with its own reason `subscription_suspended` while refunds owed, cancellations and existing bookings go through, never weakens or turns off any other rule, and passes every case in `apps/fleet/test/fixtures/licence-vectors.json`.
- **The bundle does none of its part yet.** It does not send `reports_sent`, `replies_by_language` (no longer read by anything since 9 Nov, so optional) or `open_obligations`, does not keep or check the lease, does not send the owner's notice, does not run the final-stop steps, and does not show the licence in the panel. Owner: the `agents` repo. Trigger: the next bundle release after fleet is hosted (fleet first). Done when: every step in the README's "What the bundle does with the lease" has a test in the agents repo, including a lease played back, a lease signed by another key, a clock set back, and an extension.
- **Razorpay's Invoices API was never called.** `createInvoice` and `fetchInvoice` in `src/razorpay.ts`, the invoice's fields (`status`, `amount`, `amount_paid`, `currency`, `short_url`) and the events (`invoice.paid`, `invoice.partially_paid`, `invoice.expired`, and a payment's `invoice_id`) are from memory of Razorpay's API, not checked against its current documentation. Trigger: the first live invoice. Done when: the client is read against Razorpay's documentation, run once in test mode, and a test-mode webhook of each kind is replayed through the stand-in's tests.
- **A Razorpay invoice can be made twice.** Issuing asks Razorpay first and records the link after; if the answer is lost, issuing again makes a second Razorpay invoice (the receipt `geo-<operator>-<month>` is sent, but whether Razorpay refuses a repeated receipt was not checked). Only the linked one counts, so nobody is held back wrongly, but an Operator could see two payment links. Trigger: the first issue that fails halfway. Done when: issuing looks for an invoice with that receipt first, or the admin cancels the stray one, with a test.
- **The invoice is ex GST, one line a month.** Geometer is not yet registered for GST and no GST invoice is made (D77). Trigger: registration.
- **The emergency extension is not delivered anywhere.** `licence extend` signs it and writes a file; the bundle has no command to take it and nothing publishes it. A fixed address on geometer.dev that the bundle reads while fleet is quiet is a proposal and needs the owner's yes, like any deploy. Trigger: before enforcement goes on. Done when: a server takes an extension from a file and from the published address, with tests.
- **A fleet restored from an old backup** issues serials from at least the clock's seconds, so servers take its leases; but it forgets notices sent after the backup, so a shop in its wind-down may be warned again and its stop moved later. Nothing is ever less gentle for it. Trigger: the first restore drill of fleet itself (D70). Done when: the drill checks both.
- **A notice counts from when it is queued, not when it reaches the Operator.** The wind-down waits 7 days after the warning was queued, and the stop 7 days after its notice was queued; a notice whose every try failed (the alert retries end after about two hours) does not hold either back, and the default `log` notifier always "succeeds", so reading a delivery would not help either. The panel's `licence_due` and `licence_warning` codes are the second way the Operator hears of it. Trigger: an Operator who says they were never told. Done when: the gate reads a delivery by a notifier that reaches the Operator (mail or WhatsApp), or a notice that was given up on is queued again each day until one gets through, with a test.
- **The Operator's notices need a WhatsApp way to reach them** (fleet is to run IPv6-only and Zoho's SMTP has no IPv6, so alerts may move to WhatsApp). Nothing in `licence.ts` is mail-specific: a notice goes through whichever notifiers are configured, and carries `rule` (`licence_<stage>`), `partner_id` and `month` beside its English text, so a WhatsApp notifier can fill an approved template from fleet's records rather than send the free text. What does assume email: the recipient is the Operator's `contact`, which the registry requires to be an email address, and the Razorpay invoice asks Razorpay to email its link (`email_notify`; Razorpay's own mail, not fleet's). Trigger: the WhatsApp notifier (D100). Done when: an Operator has a WhatsApp number on record, the notifier sends each licence stage as a template to it, and the Razorpay invoice is sent with the Operator's number as well.
- **The notices are English.** The Operator's notices use the alert notifiers; the panel says the warn codes in the shop's language. Trigger: an Operator who reads Hindi, Malayalam or Kannada, or the WhatsApp notifier (D100). Done when: the notices are in the Operator's language.
- **`work_waiting` reads counts, not cases.** It alerts when a kind has been above zero for 2 days without a break, which a busy shop's steady trickle could trigger with no case old. Trigger: the alert fires for a shop whose cases are all recent. Done when: the bundle sends each kind's oldest age (a count of seconds, under 999,999), and the rule reads that instead.
- [x] **The Second language number is a proposal.** Resolved by removal, 9 November 2026: the owner removed the badge ("badges are for Operators and builders, 'Second language' badge really doesn't matter to them"), so there is no number to decide (D78, ADR-0064).
- **Which shops an invoice holds back is a written rule, not yet the owner's decision**: the shops it charged a fee, while they are still with that Operator. Trigger: the owner reviews B13. Done when: the owner confirms it, or the rule changes in `chargedShops` (`src/collect.ts`) with its test.
- **Auto-issue is off by default.** With `licence.auto_issue`, the hourly check issues last month's invoices for every Operator who had a shop in it; `issueDue` is tested directly, the service's hourly timer is not. Trigger: the second month of invoices. Done when: a service test runs the hourly job across a month's end.

## D75 — `geo-guard compile` and the Bookings upstream templates: what they do not do (3 November 2026)

Owning work: B14 and B19 Phase 1 of the implementation plan. No qualification case covers this yet; it gets one with the engine-run crash test (Phase 2). Revisit all of it when the first live client's Guards are set up.

- **FIXED (3 November 2026, later): Guard did not check that a bundle's tool matches `tool` in `guard.toml`.** With another name every rule was "not applicable", every listed route was forwarded, and nothing was counted; `a_guard_whose_tool_differs_from_the_specs_protects_nothing` pinned an out-of-range deposit going through. Now a bundle whose rules, limits or intents name another tool is refused wherever a bundle is loaded: at start (exit 1, one line naming both tools), on `POST /admin/policy` and a rollback, when the store's active policy is for another tool, on a reload whose file changes the tool (nothing is applied), and in `verify-bundle --config`. The test is `a_guard_whose_tool_differs_from_the_specs_is_refused_at_start`. Beyond that one cause, the Guard now runs **tripwires** (calls derived from its own rules that must not be allowed) at start, after a reload or rollout and every `tripwire_interval_s`; a mismatch forced past the load checks fails them and turns the Guard not-ready and refusing (`the_same_mismatch_forced_past_the_start_check_is_caught_by_the_tripwires`). What stays open is in "Tripwires" below. Routes carry no tool in the bundle (an operation is only a name), so the check reads the rules, limits and intents; a bundle with no item that names a tool cannot be mismatched and protects nothing in another way (the compiler refuses a spec with no rule).
- **A provider 5xx on a call Guard tracks is passed through unmarked.** Guard records the refund as having an unknown outcome (and keeps its reserved capacity), holds the identical repeat, and never resends it; but the 5xx itself reaches the runtime exactly as Razorpay sent it, with no `guard` object and no `Guard-Outcome: unknown` (`tests/compile.rs`, `a_provider_5xx_on_a_refund_is_passed_through_and_the_repeat_is_held_not_sent`). The runtime has to know that a 5xx on a refund means "maybe". Fix: the same marker a lost answer gets. A 4xx is treated as "nothing happened" and the repeat goes with a new idempotency key (`...-1`); if a provider ever answers 4xx for something that did happen (a 409 about an idempotency key in flight is the case to check at Razorpay), that is a double-refund path.
- **Calls with no `at_most_once_effect` rule are not deduplicated by Guard.** A repeated `create_link` makes a second payment link; a repeated WhatsApp `send` sends twice. Both count against their caps. The runtime owns deduplication for these; Guard only bounds how many.
- **Product choices in the Razorpay template that the pathway author should confirm.** The refund intent is keyed on `payment_id`, so there is one refund per payment, ever: a later partial refund of the same payment is refused (409). Key it on `["payment_id", "receipt"]` (a unique reference the runtime sends) to allow several. A repeated large refund asks the owner again before it is answered from the record (the approval text does not say it was already paid).
- **FIXED: the count limit's refusal text showed "0.00 of 0.00", and a limit refusal had no code of its own.** The text now says the real count and cap (`2 of 2 calls already counted`; a spend limit says `90000.00 of 100000.00 already reserved ...; this call adds 45000.00`), and the refusal carries `guard.reason_code: "limit_exceeded"` and a `detail` with the limit, kind, used, requested, cap, window and `resets_at_ms`. `guard.code` stays `refused_by_policy` and `retry` stays `no`: making `code` itself `limit_exceeded` would break any client that tests `code == "refused_by_policy"`, so the specific cause sits beside it. Exact shape: [guard-for-pathways.md](guard-for-pathways.md#refused-by-a-limit). Still open: `retry` is `no` even when the window resets in an hour; the runtime reads `detail.resets_at_ms` to say "tomorrow". A `reason_code` for the other refusals (a rule, an unlisted route) was not added.
- **Path parameters are forwarded as written.** Guard matches `{id}` after percent-decoding and sends the original path on. `GET /v1/payment_links/%2e%2e` matches the read route and reaches the provider with `%2e%2e`. Whether a provider normalizes that to another route was not examined, and no route in the templates is known to be reachable this way. Fix if wanted: refuse a parameter that decodes to `.` or `..` or contains `/`.
- **FIXED: allowlists matched the end of a value** (`allowed_suffixes: ["123456789012345"]` also admitted `9123456789012345`). The spec has `"match": "exact"` with `allowed_values`, and the WhatsApp, Calendar and model templates use it. It is compiled as a `forbidden_call` with one `unless` condition per value, so the **bundle schema, `contracts/schemas/core.toml`, the generated Rust, TypeScript and Python, the rule digest and geometer-verify's codecs did not change** (a new field on `argument_allowlist` would have changed all of them; this was chosen for that reason, and recorded in the ADR-0056 addendum). What it costs: an exact rule reads as "forbidden unless" in a bundle, so `coverage()` and the refusal text were reworded for a forbidden call with `unless`; it compares the argument as written (case-sensitive, top-level name only, text only); and the spec's `schema` stays 1 because the field is additive and an older compiler refuses it as unknown. The default `"suffix"` form still matches the end of a value.
- **`freeBusy` is not pinned to the shop's calendar** (it names calendars in a list a rule cannot read). The model templates pin the model but do not bound `max_tokens`. WhatsApp's 24-hour window, template approval and opt-out are the runtime's, not Guard's.
- **No Razorpay receipt lookup and no key retention in the template.** An uncertain refund is held for a person (`POST /admin/intents/resolve`). Razorpay's refund list (`GET /v1/payments/{id}/refunds`) would answer "did it happen" if a `receipt` is sent and matched; that, and `retry_safe`, wait for Razorpay's documented key retention and a run against the test mode. The `X-Refund-Idempotency` header, its format and the "no amount means the whole payment" rule were read in Razorpay's documentation on 3 November 2026, not exercised.
- **One Guard per upstream, so five containers and five stores per client.** An approval id belongs to one upstream's Guard; the relay must know which. Phase 2 (one Guard per client with routing) removes this.
- **Approval lifetime.** `approval_ttl_seconds` is 60 to 604800 (seven days) in the compiler; the engine and `geo_rules::guard` check no maximum. The Razorpay template now holds a refund for the owner for 21600 s (six hours, was 900): a salon owner answers on WhatsApp between clients. The wait runs from the hold, not from the approval, so a late approval leaves the runtime less time to retry the identical call (until the expiry less `upstream_timeout_ms`). A pending approval stays approvable for the whole six hours even if the runtime has given up on the call. The engine's `now + ttl * 1000` is now saturating, so a hand-built bundle with an absurd value cannot overflow.
- **Tripwires: what they do not cover** (ADR-0056 addendum). They test the rules that are decided from one call (`argument_bound`, `argument_allowlist`, `call_bound_approval`, `forbidden_call`, and the exact allowlist). **Not self-testable, and counted as that, never as passed:** `at_most_once_effect` and its intent ledger, every spend and count limit (they would have to reserve capacity in the store), a rule on an operation no route reaches, and any rule family that is not decided from one call. So a broken limit counter or a wrong intent key is not found by them; the tool check finds a limit or intent for another tool, and nothing else watches the counting. A tripwire uses the built-in rule evaluator, not a substitute passed to `Guard::new` (only tests do that). It does not run the approval lookup, exceptions, kill switch, tool pins or fail policies, because those read or write state: it proves the route, the Guard's tool and the rules, which is where the failure that D75 recorded sat. The default interval is 300 s, so a setup that breaks after start (a restored store, another writer on a shared database) is found within five minutes, not at once. A Guard that only watches (shadow) goes not-ready on a failure but keeps forwarding, because watching never blocks. Revisit with: the engine-run crash test (Phase 2), which should break each of these on purpose; and counting tripwires if the store ever gets a read-only "would this fit" call. Three smaller things, none of them fixed: (1) when the policy changes, every call in flight finds the digest stale and runs the tripwires one after another under the lock, each run reading and decoding the bundle from the store, so a busy Guard can stall briefly at a rollout; a second digest check after taking the lock would collapse them. (2) **A failed self-check leaves no audit trail:** the calls it refuses go through the early 503 path, save no decision and write no evidence, and the failure itself is on stderr and in the `geo_guard.tripwires_failed` gauge and `/admin/status` only, not in the ledger. (3) `geo-guard mcp-stdio` runs the tripwires and refuses while they fail, but prints its `ready` line regardless.
- **`reviewed_by` is the spec's word.** The compiler records four accepted reviews under that name and says in its output that it did not check a person looked. There is no signature on the spec.
- **`fail_open` is refused in schema 1**, not only for operations tied to the store. If a pathway needs it, it needs a reason in an ADR first.
- **The image entrypoint changed** (`geo-guard`, default command `run`): `docker run IMAGE --config x` no longer works; write `run --config x`. The Kubernetes `ledger-writer` manifest's `args` mean what they say now; before, read from the old entrypoint, they would have run Guard's `run`. This was not run on a cluster.
- **Windows reset at UTC multiples**, so a "per day" cap resets at 05:30 IST. A window aligned to the shop's day would be a new option on the limit.
- **Not done here:** the deploy bundle that runs these (B9), the approvals relay (B10), the token refresher, the load test and kill-under-load checks of the fail-closed minimum (B14 items 1 to 4), the two-week soak of the demo salon (item 5), and any run against the real services.
- **The published Guard image `ghcr.io/geometerlabs/geo-guard:pathways-preview.1` is unsigned and not production-qualified (4 November 2026).** (1) **No signature.** The image is not signed with cosign (open source; keyless needs a CI identity, a key needs a place to keep it), so a builder pins the index digest and has nothing to verify it against beyond the release record in the runbook and the Explanation entry. Trigger: before the image is used by anyone who does not talk to the owner, or when releases move to CI. (2) **The "not qualified for production traffic" wording stays** (`ARG DESCRIPTION` in `tools/release/Dockerfile.guard`, the index annotation, the NOTICE) **until the fail-closed minimum (B14 items 1 to 4) passes**; then a new tag with the wording removed, not an edit of this one. (3) **`:pathways-preview` is a floating tag**; only the index digest is stable, and deploy bundles must pin it. (4) **`ghcr_index.py` exists because buildx drops index annotations on Docker-format images.** If the Guard image build moves to OCI output (`--output type=oci` and `docker load`, or a builder with the `docker-container` driver), `imagetools create --annotation` works and the script can go. (5) **The notices are a superset:** `THIRD_PARTY_NOTICES.txt` and the SBOMs cover the whole workspace and the web workspace, not only what `geo-guard` links, because `notices.sh` works per workspace; a Guard-only list needs `cargo about` on the Guard manifest. (6) **Licence field: fixed in the source 4 November 2026 (owner).** The workspace says `license = "LicenseRef-Geometer-Alpha-Terms"`; `geo-contracts`, `geo-verify` and `contractgen` (also published in `geometer-verify`) say `Apache-2.0`; `cargo deny` and `cargo about` skip Geometer's own crates (`private.ignore`). The published `pathways-preview.1` was built before the fix, so its SBOMs still call the closed crates Apache-2.0; **it is superseded but lives in the same package, and GHCR visibility is the package's, so making the package public publishes `.1` (and the untagged manifests) too unless the owner deletes those versions first; `pathways-preview.2`, built after the fix and pushed on 4 November (index `sha256:64a12ed0cb53...`, tags `pathways-preview.2` and `pathways-preview`; Explanation entry of that date), is the one to make public.** (The owner deleted `.1` before making the package public on 4 November; see (8).) Its SBOMs give the closed crates `LicenseRef-Geometer-Alpha-Terms` and `geo-contracts` / `geo-verify` Apache-2.0 (`tools/release/sbom-own-licences.py`). The notices of releases built before 4 November still say Apache-2.0 too. (7) **Untagged Docker-format manifests:** the two from `.2`'s push remain in the package (the same images as `.2`'s platform manifests, in Docker format); nobody should pin them. (8) **Visibility:** public since 4 November 2026 (the owner's click; it cannot be undone). Before it, the owner deleted `pathways-preview.1`, its two platform tags and the three untagged manifests from its push, so the package holds five versions, all `.2`. Checked without credentials: the token endpoint answers 200, `pathways-preview.2` and `pathways-preview` resolve to `sha256:64a12ed0cb53...` with the four annotations, `pathways-preview.1` answers 404, and every blob of both platform manifests (17 each) downloads and matches its digest. (9) **Two small SBOM blemishes, both in `pathways-preview.1` and `.2`.** The `bom-ref` values record the absolute path of the checkout the SBOMs were generated in (the binaries do not: they are built with `--remap-path-prefix`), and `sbom-web`'s root component `geometer-web` states no licence because `apps/web/package.json` has no `license` field. Fixes when wanted: generate the notices from a checkout under a neutral path (or rewrite the `file://` prefix in `notices.sh`), and add `"license": "SEE LICENSE IN TERMS.md"` (or `LicenseRef-Geometer-Alpha-Terms`) to the web package and its lockfile entry. Neither makes the `NOTICE` untrue, which speaks of crates.
## D74 — Leads checked for `0.1.0-alpha.3` (1 November 2026, release plan A20)

Four leads from the study guide's helpers, each read against the code and confirmed or dismissed.

- **The supervisor killed Guard after 5 s, whatever its drain.** Confirmed: `geo-guard run` drains for `drain_ms` (3 s by default) and then waits up to the provider timeout plus 2 s for calls in flight, but `supervise` sent SIGKILL 5 s after SIGTERM. Fixed: the supervisor waits for that time plus a second (`stop_grace_ms`, from the configuration).
- **Each stdio MCP server in guard mode runs a whole Guard.** Confirmed: `geo mcp proxy` hands a stdio server to `geo-guard mcp-stdio`, which builds a Guard and its listeners for that one server. Several of them on one configuration share the store (SQLite, or Postgres) and the evidence ledger, whose appends are serialized across processes, so decisions and evidence stay whole; only the first binds the configuration's ports, and the others used to drop that failure silently. Fixed: a bridge without its own admin port now says so and names the Guard where held calls are approved. Left: one Guard process (memory, a reconciliation thread) per guarded stdio server. Trigger: someone runs several guarded stdio servers on one machine, or production Guard slice 20.
- **`unlisted_tools` lets calls through when unset.** Dismissed: unset keeps the earlier behaviour, in which enforce refuses an unlisted route and watch forwards it, because watch never blocks anything; the call is recorded as an unguarded-route bypass, and `geo-guard migrate-config` points out that the setting is absent. Every configuration Geometer writes sets `unlisted_tools = "deny"`.
- **`geo mcp mode --for` was ignored.** Confirmed: `mode` takes only pass and guard, which never end on their own, so the end time it wrote was never read. Fixed: the option is gone (`geo mcp try` and `geo mcp record` keep theirs).
- **`geo mcp wrap --pack` has no effect** (release plan A19). Its help says so ("coming; the name is kept in the entry and has no effect yet"): the proxy reads the name and ignores it, because a try's pack is chosen by `geo mcp try --pack`. The CLI page no longer lists it. Trigger: a wrapped entry that should answer from a pack without `geo mcp try`.

## D76 — The R11/R12 corpus harness: retired 4 November 2026 (closed); the agent corpus is left for later

The owner decided on 3 November 2026 to retire the R11/R12 corpus harness (implementation plan section 11). It was applied on 4 November with
the convention in [ADR-0057](adr/0057-retire-old-market-packs-and-corpus-harness.md) part B: `tools/r12_eval.py`, `r12_freeze.py`, `r12_case.py`,
`test_r12.py`, `onboarding_parity.py`, `f_fidelity_run.py` and `r11_run.py` (2,188 lines), the GCP runner's R12 development and held-out modes, and
the required cases `R11-tls-onboarding-live`, `R12-onboarding-parity`, `R12-fidelity-live` and `R12-eval-harness` are gone, with dated gaps text on
both gates. Evidence directories, `qualification/r12` and the shared corpus tools (`corpus.py`, `corpus_run.py`, `authorized_run.py`,
`agent_corpus_run.py`) stay. To restore it, take the harness from the parent of the retirement commit.

- **Left for later.** `tools/agent_corpus_run.py` (347 lines) and the four non-required R4/R5 corpus cases that run it are not part of "R11/R12";
  retire them with the agent corpus when the owner decides.

## D81 — Guard reads a bounded number as the provider would; a settled repeat says it is done: what is left (8 November 2026)

Owner: `adapters/boundaries/guard`, `crates/geo-rules` (ADR-0060). Found by the companies kit (B58). No qualification case was
run; the cases whose inputs changed are listed in the ADR's commit message and the round's report.

- **`call_bound_approval` and spend limits still read a numeric string as its number.** A hold is never a pass, and many
  deployments hold text amounts today (the test world's money is `"5.00"`). A spec that wants the type enforced puts an
  `argument_bound` on the same field, as the Razorpay template does. Trigger: a spec with an approval or a spend limit on
  a field that no bound covers, for a provider that reads text differently. Done when: the approval rule and the limit
  take the same `encoding` and refuse the other form, with a test per family.
- **`.geometer/rules.toml` cannot declare `encoding`.** A bundle built from an engine project (`geo guard bundle`) has no
  encoding on its bounds, so the Guard that runs it now wants JSON numbers; an agent that sends money as text through it
  is refused by name. Explore still reads either. Trigger: an engine project whose provider takes text amounts. Done
  when: `encoding = "string"` in rules.toml reaches the rule, with a test in `explore.rs`.
- **A decimal written as text with a fixed scale** (`"10.00"` and never `"10"`). `"string"` accepts any exact decimal
  where the bounds have decimals. Trigger: a provider that rejects `"10"`. Done when: the encoding can name a scale.
- **Tripwire counts grew by one per `argument_bound`** (the Razorpay template: 6 becomes 8). The agents repository's
  panel and deploy summaries add tripwires up into "limits proven N of N"; their test fixtures hard-code 4/4, 6/6 and
  9/9 and are not computed, so they still pass, but a real deploy now shows larger numbers.
- **The agents repository relies on the old words in three places** (not edited here): the companies kit's end-to-end test
  expects `"60000"` written as a string to be refused "above the highest allowed value" (still 403, now "is text ...
  not a JSON number"); `companies/Explanation.md` lines 49 and 58 describe the old behaviour; `openapi-to-spec` suggests
  bounds on numeric *query* parameters, which must now carry `"encoding": "string"` (the compiler refuses them
  otherwise). The bookings runtime reads a 409 as "nothing was refunded"; after a person settled a refund as `happened`,
  the 409 now has `reason_code: "already_done"`, which it should read as done.
- **Explore does not say that the Guard would refuse a call's encoding.** It judges the number a recorded call means.
  Trigger: a user surprised that a check was clean and the Guard refused. Done when: Explore reports it as its own finding,
  from the same function (`wire_number_problem`).

## D82 — Approval by several named people (B37): the relay's contract, and what Guard does not do (8 November 2026)

Owner: Guard's side is `adapters/boundaries/guard` (ADR-0061); the relay is `agents/modules/approvals`, which was not edited
in this round. B37 in the workspace plan.

**The contract the relay needs** (exact; Guard's side is built and tested in `tests/approvals.rs`):

1. **Configuration** (`bundle/generate/guards.ts`). Keep the single-owner role as it is for the Bookings and Fees
   templates. For a group:
   - one `[[roles]]` entry per amount tier, each with the same `tools`, `operations`, `rules` and `tenants`. The
     lower tier has `max_amount` (in the rule's units) and no `approvals_needed`; the higher one has no ceiling and
     `approvals_needed = 2`;
   - one `[[approvers]]` entry per person, holding the right role;
   - one `notify_secrets` entry per person.

   `approvals_needed` is 1 to 20; 1 means one. The status warns when a role needs more approvers than hold it.
2. **The runtime names who asked.** On a call a person asked for, the runtime sends `Geo-Requested-By: <approver id>`
   (ids separated by commas, at most 8, each an id).
   - Guard records them on the hold, never forwards the header, and refuses a malformed one (400, `bad_request`).
   - The retry after approval does not need it.
   - The header is the agent's word. The relay must also check that the requester it knows from the case is listed in
     `requested_by`, and alert the builder when not.
3. **Reading** (`GET /admin/reviews`, with the relay's read credential, as today). A request that needs several approvals,
   or names who asked, adds:
   - `approvals_needed` (number) and `approvals_given` (number);
   - `votes`: a list of `{approver, decision: "approve"|"deny", role, at_ms}`, oldest first;
   - `requested_by` (ids);
   - `may_still_decide`: the ids of approvers who may answer it now. It is the same for every reader, sorted, and leaves
     out requesters, people who answered, removed approvers and roles it has not escalated to yet.

   The relay asks **exactly** the people in `may_still_decide` that it has a number for. `you_may_decide` still describes
   only the reading credential; do not use it to choose whom to ask. A request without these keys is a single-owner
   request: handle it as today.
4. **Asking.** One ask per (approval, approver), each with its own fresh one-use code, accepted only from that approver's
   number. The relay's store key changes from the approval to the pair. Codes stop with Guard's expiry, as today.
5. **Answering:** `POST /admin/notify`, signed with **that approver's** secret, `approver` set to their id; body as today.
   - **200**: the vote is recorded. Read `state`:
     - `pending`: more approvals are needed. Tell this approver "recorded, waiting for N more" (`approvals_needed` minus
       the approve votes) and do **not** tell the runtime;
     - `approved`: tell the runtime `approval_decision` approve, and tell the others their ask is closed;
     - `denied`: one person said no. Tell the runtime deny, the others that it was refused, and the requester.
   - **409 "approval X is already approved by asha: each approver decides once (1 of 2 approvals so far)"** (or "already
     denied by asha"): this approver's earlier answer was recorded, for example a retry after a lost reply. Compare it
     with their decision, as today's `/already (\w+)/` does.
   - **409 "approval X is already approved"** (no "by"): the request is decided. Read it again for `state`.
   - **409 "... expired before it was decided"**: expired, as today.
   - **403 "... asked for this call, so may not approve or deny it"**: a requester was asked. That is a relay bug; alert.
   - **403 "... may not decide this request: ..."** is a role or escalation problem, as today.
6. **The runtime** sends the identical call again only after `approved`, as today.

**What Guard does not do:**

- It does not know phone numbers or codes; the one-use code per person is the relay's, as before.
- It cannot check `Geo-Requested-By` itself. A taken-over runtime can leave it out. Trigger: a signed request from the
  person's phone. Done when: Guard checks a signature over (approval digest, requester).
- **Any one deny refuses.** A majority rule, "never two from one household", and weights are not built (ADR-0061).
- **Mixed releases on a shared store.** A replica of an earlier release approves a two-person request on one answer and
  uses it on its own; upgrade every replica before a role asks for more than one approval. A new replica refuses to use
  such an approval. Trigger: a rolling upgrade in production. Done when: a migration moves the oldest allowed writer up,
  one release after this one.
- **"Done" labelled by its evidence** (B37's second half) is a records concern in the agents repository. Guard carries:
  - `votes` and `requested_by` on the approval and in its evidence entry;
  - `confirmed_by = "operator:<admin id>"` on an intent settled by hand (ADR-0060);
  - `confirmed_by = "receipt_lookup"` or the provider event when the provider's own record settled it.

  The records side should label "done" from these. Nothing more is needed from Guard for it.

## D83 — Guard's licence check (B13): what is left, and the agents repo's change (8 November 2026)

Owner: Guard's side is `adapters/boundaries/guard` ([ADR-0062](adr/0062-guard-licence-lease.md)); the bundle is
`agents/bundle`, which was not edited in this round. B13 in the workspace plan. Fleet's half is D80.

**The exact change the agents repo makes**, in this order:

1. **The Guard image.** Pin a geo-guard image built from this commit or later. The build sets `GEO_GUARD_LICENCE_KEYS`:
   for the proof run, to `adapters/boundaries/guard/tests/fixtures/licence-test-key.txt`; for a release, to the file of
   fleet's production public keys. An older image refuses nothing for the licence. This one refuses a `guard.toml` with a
   setting it does not know. So write the block only with an image at least this new. `geometer.json`'s `licence.keys`
   must list the same public keys the image has built in.
2. **`generate/compose.ts`.** `Dirs` gains `licence: string`: the server's `state/licence/` (`licencePaths(dir).root`),
   filled in where `deploy.ts` builds `Dirs`. Each per-shop Guard (the shops' loop, and the own-agents' loop) adds the
   volume `` `${dirs.licence}:/run/geometer/licence:ro` `` to its extra volumes (for the calendar Guard, beside the
   `google-auth` volume it has). The model Guard does not get it.
   - Mount the **folder**, not single files: the deployer replaces the lease and seen.json by rename, and a single-file
     bind mount keeps showing the old file.
   - The deployer creates `state/licence/` and `state/licence/extensions/` (0755) before `compose up`. Otherwise Docker
     makes them as root and the deployer cannot write. `writeAtomic`'s 0644 files are readable by the Guard's user
     (65532).
3. **`generate/guards.ts`.** `TomlOptions` gains `licence?: { deployment: string; shop: string; ownerNumbers: string[] }`.
   `guardToml` appends, when it is set:

   ```toml
   # Fleet's signed licence lease (plan B13, monorepo ADR-0059 and ADR-0062), checked offline with the public keys built
   # into Guard's binary. Read again when the files change; never a restart. No lease file, or a shop the lease does not
   # list, restricts nothing.
   [licence]
   lease_file = "/run/geometer/licence/lease"
   seen_file = "/run/geometer/licence/seen.json"
   extensions_dir = "/run/geometer/licence/extensions"
   deployment = "<server.id>"
   shop = "<the shop's id, or the own agent's id>"
   # In the wind-down, refused with reason subscription_suspended (not a policy denial); in the final stop, also a send,
   # except to the owner's number. Never refused, in any state: refunds, cancel_link, reads, lists, patch, delete.
   wind_down_refuses = ["create_link", "insert"]
   stopped_refuses = ["create_link", "insert", "send"]
   owner_numbers = ["<settings.owner.whatsapp>"]
   ```

   - `deploy.ts` (and `agent/guard-process.ts`) pass it for every per-shop Guard (Razorpay, WhatsApp, calendar), never for
     the model Guard.
   - `deployment` is `server.id`, the id fleet's lease names. It must match `[a-z0-9][a-z0-9_-]{0,63}`, or Guard refuses
     the file.
   - `owner_numbers` is the shop owner's WhatsApp number from the settings (the Fees centre's owner for Fees). Without it,
     the final stop refuses the owner's own notice too.
   - The block on the WhatsApp Guard is what lets the stop notice through.
   - For an own agent (`pathway: own-agent`), `shop` is the agent's id. That closes "an agent someone else wrote is not
     restricted by the lease".
4. **`test/drift.test.ts`** needs no change: the monorepo's three per-shop templates carry `[licence]` now. **Until
   step 3 lands, it fails** for razorpay, whatsapp-cloud and google-calendar ("drifted from the generator"), because the
   templates have a table the generator does not write.
5. **The runtime** (`modules/core/http.ts`, `classify`). Guard's refusal is a 402 with `guard.code` and
   `guard.reason_code` both `"subscription_suspended"`. Today it falls through to a plain `GuardError` (still never a
   success). Add a `GuardSuspendedError` for it and treat it as the runtime's own licence refusal (`LICENCE_RULE`): never
   retried, never queued for later, the customer pointed to the shop. Over MCP it arrives as the tool's error with the
   same `guard` object.
6. **The proof run** (`bundle/test/proof/run.ts`) checks:
   - a lease signed with the test key that winds a shop down pauses a payment link at Guard as well as in the runtime;
   - a refund still goes through;
   - `GET /admin/licence` on each Guard shows the state the panel shows.

   Then mark the bundle's "Guard does not check the lease" done.

**What Guard does not do:**

- **The lease held is not persisted.** After a restart Guard takes whatever the lease file holds. An older lease written
  there by hand is refused only by the deployer's `seen.json` `kept` mark, which Guard does not read. Guard's time floor
  still holds: seen.json's `newest_issued_at` and its store's clock mark. So an old lease means the wind-down at most,
  and can lift a stated final stop to a wind-down. Trigger: a builder found doing it. Done when: the token held is kept
  in Guard's store and refused below its mark after a restart, with a test.
- **No published fallback for extensions.** An extension reaches Guard only when the bundle writes it into
  `state/licence/extensions/` (the bundle's own item). Nothing here reads geometer.dev.
- **The operations are a list, not a meaning.** Guard refuses what `[licence]` names. A new operation that is new work
  (a payout, say) is held back only if the bundle lists it. The configuration refuses only the never-refused names.
  Trigger: a template gains an operation that takes new work. Done when: the template's spec marks its new-work
  operations and the generator writes the lists from that.
- **No production key exists yet.** `licence-keys.txt` holds no key. A release build must set `GEO_GUARD_LICENCE_KEYS`;
  a build that forgot checks no lease, and says so at start and in `/admin/status`. The release runbook's build step
  names the variable and the check (`GET /admin/licence` shows fleet's kid with `test_key: false`); no script enforces
  it. Trigger: the first release with the licence on. Done when: the release script refuses a Guard built without fleet's
  key, or with the test key.
- **`tests/licence.rs` needs the variable.** Run without it, it fails at once with a message naming
  `GEO_GUARD_LICENCE_KEYS` and the fixture. So the one case that runs the whole suite, `R15-pg-whole-suite`, now sets it in
  its run line. That case runs on Postgres in Docker; no SQLite case runs `tests/licence.rs` yet. Trigger: the
  requalification at the end. Done when: a case runs
  `GEO_GUARD_LICENCE_KEYS=$PWD/adapters/boundaries/guard/tests/fixtures/licence-test-key.txt cargo test -p geo-guard --locked --test licence --test licence_format`
  (with `tests/licence_format.rs`, which needs no variable).
- **Not run in Docker, nor on Postgres.** The tests run Guard on SQLite, over real sockets, on files. The shared store
  changes nothing here (the licence is per process, read from files). Trigger: the bundle's next proof run. Done when:
  it runs with the mount and an image built with the test key.

## D84 — Fleet's own backup and WhatsApp alerts: what is left (8 November 2026)

Rationale: ADR-0063. Affected code: `apps/fleet/src/backup/`, `apps/fleet/src/notify/whatsapp.ts`, `deploy/infrastructure/modules/fleet_backup`. Nothing was run against Google or Meta.

1. **Never run for real.** Trigger: the owner's first apply. Done when: `backup now`, `backup drill` and `backup restore` pass against the real bucket on the real VM, and the metadata token over IPv6 reaches `storage.googleapis.com`.
2. **Meta has approved nothing.** The three English templates are written, not submitted; the slot rules (one line, 300 characters here, no run of four spaces) are from Meta's documented frame and may be stricter in practice. Trigger: the owner's WhatsApp Business account. Done when: each template is approved as UTILITY (Meta may reclassify one as MARKETING, which costs more) and a real alert reaches a phone.
3. **Hindi, Malayalam and Kannada** templates wait for a native review; the config refuses any language but `en`. Done when: reviewed texts are in `whatsapp-templates.json` and the notifier picks the template by the Operator's language (a new column).
4. **No fallback to mail when WhatsApp gives up** on an Operator's alert, and a retry after a partial failure sends again to a number that already got it. Done when: the mail delivery is held until WhatsApp is sent or given up, and sent numbers are remembered per delivery.
5. **Meta's own delivery receipts** are not read (a 200 means accepted, not delivered), and the Graph version (`v23.0`) is a guess to be checked. Done when: a status webhook, or a daily check, marks undelivered alerts.
6. **The backup key.** Two recipients are asked for; the identity on the VM is one of them. Losing both means no restore. Done when: the owner has stored the offline identity and run `backup restore` with it once on a clean machine (the runbook says how).
7. **Copy size.** The copy is held in memory (gzipped, then encrypted). Fine for the database's expected size (megabytes); revisit at 100 MB.
8. **A change to `fleet.db` after the last night is lost** on a disk failure (up to 24 hours). Litestream, as the bundle uses, would narrow it; not chosen, to keep the fleet image dependency-free. Trigger: balances moving fast enough that a day matters.

## D85 — Fleet after the owner's decisions of 9 November 2026: the pairing rule, the cost ceiling and the one backup bucket: what is left (9 November 2026)

Built for the owner's decisions of 9 November 2026 ([ADR-0064](adr/0064-fleet-hosting-pairing-cost-ceiling.md); Explanation, "Fleet and its Terraform after the owner's decisions of 9 November 2026"). Owner: `apps/fleet` and `deploy/infrastructure`, with the bundle in the `agents` repo. Each item gives why it is not done, when to do it, and what shows it is done.

1. **~~The builders' own price list waits for the owner's yes.~~** *Done 9 Nov 2026 (ADR-0067): `licence.builder.fee`, INR 149 per live client business a month, flat, in the price list of 9 Nov; `invoice.ts` reads it for `self`-hosted shops and own agents, and refuses an invoice that would need it when it is missing. What is left is D87.*
2. **The pairing is checked when it is made, not on each heartbeat.** A shop on Geometer's server given to an Operator before its first heartbeat, which then reports `pathway: "own-agent"`, is a builder's shop held by an Operator; fleet refuses no heartbeat for that and nothing flags it. Trigger: the first own agent on Geometer's server. Done when: `partner show` and `GET /v1/partners/{id}` mark a shop held by the wrong kind of account, or an alert to Geometer does.
3. **The CLI's defaults lead to a refusal.** `partner add` makes a `partner` and `deployment add` makes a `self` server unless told otherwise, so giving a fresh Operator a shop on a fresh deployment is refused (with the words to fix it). Trigger: the owner finds it awkward. Done when: `deployment add` asks for `--hosting`, or the defaults change, with tests.
4. **~~The ceiling compares with the list price.~~** *Closed 9 Nov 2026 (ADR-0067): there is no discount, so the list price is what the invoice charges.*
5. **An idle Operator server is not looked at.** The whole-server alert needs a hosted shop in the month's cost lines; a running server with none costs money and says nothing. Trigger: a server started ahead of its shops. Done when: a heard-from Geometer deployment with a configured cost and no shops is alerted, with a test.
6. **The Operator server's monthly cost is a number someone types.** `partner_server_monthly_inr` (Terraform) or `cost_ceiling.servers_inr` (fleet's config) is null by default, and the whole-server alert says the cost is not known until it is set; it is not read from the bill. Trigger: the Operator server is created. Done when: it is set from the first month's bill, and checked again when the machine type changes.
7. **The snapshots account is create-only, and the bundle's snapshot job is not.** `bundle/backup/snapshot.ts` lists the shop's snapshots and deletes those past the keep period after each upload, which `roles/storage.objectCreator` allows neither of, so on Google Cloud the job would fail after its uploads and mark the night failed. A drill that reads the newest snapshot back from the bucket also needs read access, and the age identity, which the inventory keeps off the server. Fleet's own bucket shows one way (create and read, no delete, a lifecycle rule deletes). Owner: the bundle (the agent removing Litestream) and the owner. Trigger: before the first snapshot upload. Done when: the job leaves deleting to the lifecycle rule and the IAM matches what the job and the drill do, with the bundle's test against Google's interface or a faithful fake.
8. **The snapshots are kept 45 days, not 30.** The bundle keeps 30, but with a create-only account the lifecycle rule (`snapshot_retention_days`, 45, at least 31) is what deletes them. Costs row 9 assumes 45. Trigger: item 7. Done when: the keep period has one owner.
9. **The replies by language are stored with no reader** (four integers per shop per day in `service_daily`). Trigger: a feature that needs them, or a `/v2/` heartbeat. Done when: they are used, or dropped from a `/v2/` contract.
10. **The cost alerts reach Geometer only through `founder_contact` and the WhatsApp notifier's `copy_to`.** With neither, they reach the log only. Trigger: the Operator server goes live. Done when: one of them is set in production (README step 11 and `fleet_whatsapp`).
## D86 — The workspace app removed: what stays and what is left (9 November 2026)

Rationale: [ADR-0065](adr/0065-remove-workspace-app-releases-for-builders.md). Affected code: `crates/geo-host/src/open.rs`
and `open/`, `apps/cli/src/main.rs` (`geo open`, `geo app worker`), `apps/cli/src/mcp.rs`, `tools/release/`,
`qualification/`. Owner/gate: R10, R13.

1. **The local API outlives its UI.** **Done on 9 November 2026 (ADR-0069, decision 34).** `geo_host::open`, its route files and
   `geo open` are gone; `check_fix` starts its check through `app::start_problem_check`; the R13 scripts and the Linux runner script
   drive `geo` through its commands (`geo app start`, `show`, `stop`, `snapshot`, `geo guard`, `geo regression list`, `geo replay`);
   the host tests that went through the API call the library. `geo app worker` **stays**: `geo prove incident-check` and
   `incident-keep` start workers through it.
2. **Host features only the API reached.** **Done (ADR-0069).** Removed: granting a level or a ceiling (with the grant-derived Guard
   configuration, expiry and step-downs: `authority.rs`), launch boards, waivers and typed confirmations, the activity and containers
   views, the automatic recheck, the comparison view, certificate-link routes, Guard's backtest, approving up to an amount, denying with
   a reason, the approval card's context and history, the dated audit export and the readiness stage labels. **Kept because a command a
   person runs reaches it:** `certlink.rs` (`geo certificate publish`), `trust.rs` and the condition checks (`geo status`),
   `readiness::inspect` with its stage callback (`geo ci` progress). What `geo status` shows changed: a level is read from what Guard is
   doing, and the defaults for levels 4 and 5 no longer include a backtest or a person's confirmation (D90 item 5).
3. **`keep_check` no longer has a confirmation only a person can give.** **Done for the command (ADR-0069).** `geo regression keep` (and
   `geo prove incident-keep`) show what will be kept and ask yes or no, refuse without a terminal, and have no flag or environment
   variable around it. The honest limit, and a second path, are D90 items 1 and 2.
4. **Not run.** The scripts `guard_prove_installed.py`, `two_candidates.py`, `restart_parity.py`, `recovery_check.py`, `linux_runner.py`,
   `rel.py` and `relbase.py` were rewritten or changed on 9 November 2026 and checked for syntax only; none has run, and the commands
   they call (`geo app start`, `show`, `stop`, `snapshot`) have unit-level coverage only through `cargo check`. `license_check.py` and
   `check_support_matrix.py` ran and passed on 9 November, outside `geo-qual`, so they are not evidence. `R13-installed-restart-parity`
   (new, required, now "record parity") has no evidence. Every case whose inputs include `crates/geo-host`, `apps/cli`, `tools/release` or
   an edited case file is stale. Trigger: the requalification on the paid runner. Done when: `geo-qual check` passes or each exception is
   listed here.
5. **The GCP runner image no longer installs Playwright** (done with the release-gate trim, ADR-0066). Its tag changed, so the next submit needs `qual.py image --yes` (a Cloud Build run) first (D88 item 6).
6. **Outside this repository.** The workspace docs (`qualification.md` describes R10 as a CLI/UI/CI workflow; the plan
   and architecture describe the Desktop app and the workspace) need an owner edit. public-web still offers the Mac app
   and links removed docs pages: `src/pages/Operations.tsx` (the Mac app section, `geo open`, the "Mac app and CLI"
   lines), `src/routes.ts` (the /downloads and /docs descriptions), `src/pages/Requests.tsx` (a link to
   `/docs/grant-autonomy`), `src/data/articles.json` (a link to `/docs/recheck-automatically`), `scripts/seo.mjs` and
   `scripts/add-release.mjs` (the Mac app first, and "the workspace opens in your browser"), and `src/data/docs.json`
   until the next export. Trigger: the next release or site change (a deploy needs the owner's yes). Done when: none of
   them mentions the app, the workspace or a removed page.
7. **Carried from D17, unchanged by the removal** (limits of the host and `geo ci`): no live evidence yet of a kept
   check failing and then passing in `geo ci` across a real fix; explore, workload and replay steps cannot be cancelled
   inside the host (stopping kills the worker's process group and ownership GC removes its containers); progress is
   derived from log lines, never a percentage; findings without a schedule are ordered per tool only. Trigger and done
   when: as D17 had them (the R10 gaps keep the wording).
8. **Owner's calls.** **Done (ADR-0069).** `@geometer/init` stays on npm and in `packages/init` as a package for teams and companies (plan
   B58), is published when it changes and is not deprecated. Guard's image tag follows the release number (`geo-guard:<V>`); the
   `pathways-preview.N` tags stay in the registry. The runbook says both (section 1, 9.3, 9.6). The agents repository still pins the old
   image by name: D90 item 6.
9. **Words left from the workspace.** **Mostly done (ADR-0069):** the code they described is gone, and the comments in `app.rs`, `home.rs`,
   `trust.rs`, `conditions.rs`, the case titles and the user docs that named the API were reworded. What is left is D90 item 4.

## D87 — Prices from one source, the two price lists and the AI cap: what is left (9 November 2026)

Built for the owner's decisions of 9 November 2026 ([ADR-0067](adr/0067-two-price-lists-one-source.md); Explanation, "Fleet: one source of truth for prices, the two price lists and the AI cap"). Owner: `apps/fleet`, with the price lists, the panel, the sell guides and the bundle's side of the AI cap in the `agents` repo. Each item gives why it is not done, when to do it, and what shows it is done.

1. **Fleet's copy is made from a draft until the agents repo has `prices/`.** `apps/fleet/prices/list/2026-11-09.json` was generated from the same draft the agents job commits as `agents/prices/2026-11-09.json`; the drift test skips while the agents checkout beside the monorepo has no `prices/` folder. Trigger: the agents change is merged. Done when: `npm run prices:sync` in `apps/fleet` says `unchanged 2026-11-09.json` and `test/prices-drift.test.ts` passes without skipping.
2. **Guarded actions are not counted for the licence's fair use.** The heartbeat carries steps and messages, not Guard's count of the calls it checked, so the invoice names a business only for having more than 5 agents (`licence.builder.fair-use.agents`), never for passing 25,000 actions (`licence.builder.fair-use.actions`). Trigger: the first builder client near the line, or a Guard contract to price. Done when: the heartbeat carries each Guard's checked calls (a `/v2/` field) and the invoice notes a business above the line, with a test.
3. **A client business is named by hand.** Fleet groups a builder's shops into a business only by the name given with `shop plan --business`; the bundle does not say which client a shop serves, so two agents for one salon are two licences until someone names them. Trigger: the first builder with two agents for one client. Done when: the bundle's shop folder (or the panel) names the client business and the heartbeat carries it, or the admin route is used for every such shop.
4. **The bundle must obey `model: "off"`.** Fleet answers it and warns `ai_cap`; the agents repo's side (read the field, write `"model": "off"` into the generated runtime config when the pathway accepts it, skip understanding's step 3, the panel's words) is the agents job's. An older bundle ignores the field and keeps its model. The spend is the shop record's own estimate (`model_micro_inr`), reaching fleet through the 15-minute export, so the cap can be passed by up to a quarter of an hour of use. Trigger: the agents change is merged. Done when: a shop over its cap answers with rules and the decision model only, in the bundle's test, and the provider's bill is compared with the estimate for one pilot month.
5. **A mid-month top-up can mean a second `ai_cap` alert.** Extra messages bought raise the cap, so a shop at its cap can get its model back mid-month (the alert recovers, and its words say a new month started or more messages were bought); if it reaches the higher cap too, the alert opens again in the same month. Trigger: an Operator finds two alerts a month confusing. Done when: the alert stays open (silently) until the month turns, and only the answer's `model` follows the top-up, with a test.
6. **The `ai_cap` alert reaches an Operator without a WhatsApp number only through the deployment's contact.** On Geometer's Operator server that contact is Geometer, so such an Operator sees it only in the panel (`ai_cap`). Trigger: an Operator without a WhatsApp number. Done when: alerts about an Operator's shop are mailed to the Operator's own contact as well.
7. **The payment fee is a list rate, not Razorpay's settlement.** Fleet takes 2.36% off every recharge (`recharge.payment-fee`); a card or a rounding on Razorpay's side can make the real fee differ by a few paise. Trigger: the first live recharge. Done when: the settlement's fee is compared with the stored credit for a month of recharges, and the list changes if they differ.
8. **A builder's month priced by fleet's old tables cannot be invoiced.** The 5 and 7 Nov tables have no builder licence, so `invoiceFor` refuses a builder's invoice for a month they price. No fleet was hosted, so no such month exists. Trigger: only if one turns up. Done when: the owner names the price for it (a waiver, or a list dated in that month).
9. **The server share is the 25 shops measured.** `server.share` (INR 139 in `prices/costs/2026-11-09.json`) assumes a full Operator server at today's density; a half-empty one costs more a shop, and B50 would cut it to about INR 11. Trigger: the first month of an Operator server, or B50. Done when: a new cost file carries the measured share.
10. **The user page on deploying follows the backup change.** `docs/user/deploy-on-your-server.md` describes the nightly snapshot, the weekly check, `restore --identity` and the bucket's lifecycle rule as the agents repo's backup change has them; it was written before that change was merged. Trigger: that merge. Done when: the page's commands are run against the merged bundle.

## D88 — The tight release gate: what is left (9 November 2026)

Rationale: [ADR-0066](adr/0066-tight-release-gate-for-builders.md). Affected code: `qualification/`, `tools/geo-qual`, `tools/gcp/`,
`tools/release/rel.py`. Owner/gate: R0, R11, R13.

1. **The CI image is a release piece with no required case.** `R13-linux-image-ci` and `R13-linux-runner-refund` test the Linux
   runner and the image builders use in GitHub Actions. They are optional, and their last run on the runner (23 October) ended in
   an error. Trigger: the next requalification. Done when: they pass on the runner and are added to R13's `required_cases`, or the
   owner decides the image's smoke test in the runbook is enough.
2. **Two required cases last failed.** `R13-recovery` (`disk-full-no-leftover-containers` and the three `dependency-*` cases that
   expected a stopped Docker) and `R0-clean-build-without-donors` failed on 29 October and were not fixed by this change. Trigger: the
   next requalification. Done when: both pass, or the failing scenarios are fixed or listed here with a reason.
3. **`R5-store-live` is one 26-minute test function.** It cannot be shared between VMs without being cut into several tests, so it
   sets the runner's floor at about 26 minutes. Trigger: a run where it is the last to finish by a wide margin. Done when: it is split
   by scenario, with the whole-store assertions still made once.
4. **`R13-installed-restart-parity` and `R16-pq-costs` have never run.** The first is new and required (ADR-0065); the second is now on
   demand. Trigger: the next requalification (for the first). Done when: the first has passing evidence.
5. **Runtime reads are still declared by hand.** `geo-qual` sees what the crates compile and embed. A test that opens a file at
   run time through `CARGO_MANIFEST_DIR` is covered only if the case lists that path in `inputs`, as before. Trigger: a case that
   passes on stale fixtures. Done when: such reads are listed in the case, or declared and checked.
6. **The first run after this change rebuilds the runner image** (`qual.py image --yes`), which also proves that nothing kept needed
   Playwright's system libraries; only the file was changed and read, no image was built. Done when: the image builds and a run passes on it.

## D89 — Health at a glance from fleet: what is left (9 November 2026)

Rationale: ADR-0068. Affected code: `apps/fleet/src/health.ts`, `summary.ts`, `rollup.ts`, `accounts.ts`. Tested against fakes only; nothing was run against Firestore, and the website does not show it yet.

1. **The website does not read `shops` yet.** The account page is a separate job. Done when: `src/account/model.ts` has the shape in the README and the page shows one small state per shop.
2. **Only shops with a plan are listed.** Health comes from the shops an Operator or builder has a plan for (`shop_plans`). A builder's server that has sent heartbeats but whose shops have no plan row yet shows nothing. Trigger: the first builder with a self-hosted server and no plan row. Done when: fleet lists the shops of a builder's own servers from their heartbeats too.
3. **Days, not times.** `heardOn`, `lastGoodOn` and `lastOn` are local days, so the summary does not change on every heartbeat (the cost rule). A page cannot say "heard 3 minutes ago"; it reads the state (`silent`) instead. Trigger: builders asking for minutes. Done when: the page may call `GET /v1/me` (live, one SQLite read) for a finer time without a Firestore write.
4. **A shop with no restore test yet is `incomplete`** for up to a week after it first reports, the same as one with no Guard or no snapshot. A new shop shows this for a few days; whether that is too loud is for the owner to say.
5. **The health check is every 5 minutes, and a changed summary waits at most 10 minutes for the one before it** (`HEALTH_CHECK_EVERY_MS`, `HEALTH_MIN_GAP_MS` in `rollup.ts`). A state can show up to 15 minutes late on the account page; the alert itself is not delayed. Trigger: a complaint about lateness. Done when: the figures are in the config.
6. **A removed Firestore document is not noticed.** Fleet writes only when its summary differs from what it last wrote, so a document deleted by hand in the console stays gone until the next change or `summaries write`, which writes everyone.
7. **Eight alerts at most per shop** are listed (the oldest first). A shop with more still reads `attention`; the rest are in the alert mail and WhatsApp.

## D90 — The local API and the unreached host features removed: what is left (9 November 2026)

Rationale: [ADR-0069](adr/0069-remove-local-api-and-unreached-host-features.md) (owner's decision 34). Affected code: `apps/cli/src/main.rs`
(`geo regression keep`, `geo prove incident-keep`, the hidden `geo app` commands), `crates/geo-host`, `tools/release/`. Owner/gate: R10, R13.

1. **A shell that can fake a terminal still gets through.** `geo regression keep` asks yes or no and refuses when stdin is not a terminal,
   with no flag and no environment variable around it. An assistant that can run `script` (or any pseudo-terminal) and type `y` can still
   keep a check. The question stops the accident and the plain program, not the determined one. Trigger: an assistant that does it. Done
   when: the confirmation comes from somewhere the assistant's shell cannot reach (the agents plugin's confirmation link, a panel button),
   or the owner accepts the limit.
   *Still open (11 November 2026): the owner's answers did not cover this one.*
2. **`geo mcp try keep --yes` is a second way to keep a check** (of a recorded try, `mcp-try-*`), with a `--yes` flag that was not part of
   decision 34's list. It was left alone. Owner's call: ask the same question and drop the flag, or keep it. `geo prove incident-keep` was
   given the same question as `geo regression keep`, one line to take out if the owner disagrees.
   **Answered 11 November 2026: drop the flag.** Done: `geo mcp try keep` asks the same question as `geo regression keep`
   (`person_must_confirm`) and refuses without a terminal; `--yes` is now an unknown flag. `docs/user/cli.md`, `troubleshooting.md` and
   the tests (a pty test: refuse, no, yes) were updated.
3. **Application services only tests reach.** With the API gone these `app::` functions have no caller outside tests and were kept
   because R10-app-services (`tests/app.rs`) and R18 still test them: `model_change_plan`, `stability_plan`,
   `fill_stability_from_setting`, `allow_model_host`, `review_rule`, `app::model::suggest_rules`, `app::model::fill_model_change_from_setting`,
   `mcp_try_keep`, `mcp_wrap_apply` and `history`. (A sweep by name, not a proof: a function used only through a re-export or a macro would
   be missed.) *11 November 2026: the owner said to remove anything made dead by retiring the levels; nothing in this list was, so all stay.*
   Functions with no caller and no test were removed in the same change (`answer_question`, `close_project`, `stability_case`,
   `prove::export_project`, `suggest::guard_suggestions`, `trust::default_specs`, `certlink::published_of`, the model-setup
   background manager). Trigger: the next trim. Done when: each is a command, in use, or removed with its tests.
4. **Words left.** Conditions still carry `#/p/<project>/...` links to the workspace, `geo status` still names its next step kind
   `grant` and the autonomy map's level names (granting is gone), code comments in `app/jobs.rs`, `app/story.rs` and `facts.rs` still say
   "the workspace", and the gap prose of R10, R13 and R19 keeps the retired cases as the record. Done when: the links and kind are renamed
   with a test that reads them.
   **Answered 11 November 2026, done:** the kind `grant` is removed with the step that used it, the `#/p/<project>/...` links are
   `project/<id>/...`, and `tests/trust.rs` reads the new names. The comments in `app/jobs.rs`, `app/story.rs` and `facts.rs` that
   say "the workspace" and the gap prose of R10, R13 and R19 are still as they were.
5. **The autonomy map's levels 4 and 5 ask for fewer conditions.** A backtest and a person's confirmation can no longer be recorded, so the
   defaults for level 4 are the level 3 ones and a current certificate, and level 5 adds nothing. `geo status` shows the level Guard is
   at (0 or 1) and what the next level needs; nothing raises it. Two readings changed with it: a Guard that is set up but stopped is now
   level 0 ("nothing is watched or stopped"; it used to read as a configured level 1 that was not in force), and a Guard that is only
   watching is no longer shown as "enforced". Owner's call: keep the map as a reading, or retire levels 2 to 5.
   **Answered 11 November 2026: retire levels 2 to 5.** Done: `geo status` shows level 0 (nothing watched or stopped) or level 1
   (Guard on) with Guard's own sentence; the level 2 to 5 definitions, default conditions, "next level" text and their tests are gone,
   with the condition templates only they used. Guard's approvals, limits and exceptions are untouched. Not done: plain phrases such
   as "holds calls above X" for each tool, because the limits are in the policy bundle that `geo status` does not read. Trigger: the
   owner wants limits on the status page. Done when: `geo status` reads the bundle for the approval and the limit. `--json` changes are
   in Explanation ("Answers to D90").
6. **The agents repository pins the old Guard image by name.** `agents/bundle/lib/server.ts:84` (`DEFAULT_GUARD_IMAGE`,
   `geo-guard:0.1.0-alpha.2-pathways.1`), `bundle/README.md:39` (`docker load` of the file named after it), `bundle/Explanation.md:400`,
   `bundle/Deferred.md:111`, and the tests `bundle/test/deploy.test.ts:28`, `bundle/panel/test/{orders-flow,fees-flow,shop}.test.ts`. It
   is a locally built name, not a registry tag, and the images there are older than ADR-0062. Done when: the agents job points the default
   at `geo-guard:<release number>` or its index digest after the paid release.
7. **Grant files from an earlier version are refused, not dropped.** An earlier version kept the approvals and spend caps a grant added to a
   tool's bundle under `<home>/guard/<project>/authority/<tool>.json`. Geometer no longer reads them, so a bundle built now would have
   dropped them without a word and Guard would check less. `geo guard setup --answer watch`, `geo guard promote --confirm-production` and
   `geo guard bundle` therefore refuse, in words and with nothing changed, while such a file exists; reading (`geo guard status`,
   `setup` without an answer) still works. Only the workspace could grant, so builders have none; the owner's own home might. Trigger:
   the first refusal. Done when: the owner has moved the folder away, or decides the check can go (it is `refuse_unread_grants` in
   `crates/geo-host/src/guard.rs`, with a test in `tests/guard.rs`).
   **Answered 11 November 2026: keep the refusal as it is.** Nothing changed.
8. **Not run.** Nothing in this change ran in a container: the new hidden commands, the rewritten scripts and the terminal test with a real
   Docker check were checked by `cargo check`, `cargo test` (the counts are in Explanation) and Python syntax only.

## D91 — Pairing a builder's server by a one-time code: what is left (11 November 2026)

Rationale: plan item 14b ("the builder's one-step setup", decision 38) and decision 39 (a lease is required; a trial lease). Affected code:
`apps/fleet/src/server-pairing.ts`, `server-pairing-api.ts`, `cli-pairing.ts`, the issue route in `auth-api.ts`, schema 12 in `store.ts`; the
agents repository's `install.sh` and `bundle/lib/pairing.ts`. Owner/gate: plan items 13 (fleet hosted), 16 (the release) and 18 (the account page deployed).

1. [x] **The trial lease is a stand-in.** Wired on the integration branch (11 November): `service.ts` passes
   `billing.licence.issueTrialLease(account, server).lease` (null with the licence off), and `test/trial.test.ts` pairs a server by code
   and checks the lease with the licence key (written, not run). Left: the agents install's real run saying "The trial lease is kept".
2. **The account page has no "Add a server" yet**, and no list of a builder's servers with "Open panel" links (part 2b of item 14b; the
   website is being restyled). Fleet's side is there: `GET /v1/me/servers` (11 Nov) lists the account's servers from `deployment_owners`, each
   with its shops' health and licence lines and the panel's address from the heartbeat's new `panel_url`. Until the page has it, the admin
   makes a code by hand (`pairing code <account>`). Done when: the page asks `POST /v1/me/pairing-codes`, shows the code once, and shows
   `GET /v1/me/servers` with an "Open panel" link per server. Fleet must be deployed before a bundle that sends `panel_url`.
6. [x] **The servers list's trial day is a stand-in.** Done on the integration branch (11 November): `trialUntilOf(billing.licence)`
   (servers.ts) gives the trial's last covered day (the day before `ends_on`, as `licence trial show` prints it). **One day since 12 November**
   (follow-up 7): the heartbeat answer's `licence.trial_ends` is that same last day (`trialLastDay`, trial.ts), and the panel says "the last day
   of the trial" (agents `bundle/panel`). Before, the panel said "ends on" `ends_on`, a day later than the account page. Left: the account
   page's model (public-web `src/account/servers.ts`, the account-servers branch) reads `trialUntil` and shows "through <day>", which is
   already this meaning; no site change is needed unless its words change. Deploy fleet before a bundle that reads `trial_ends` as the last day.
3. **A pairing whose answer is lost** leaves a deployment that never sends a heartbeat (the code is spent with it). Done when: deployments
   paired but never heard from after a day are listed for the account and can be removed (the CLI or the page).
4. **Only `deployment_owners` rows made by pairing exist.** A server added by hand (`deployment add`) has no owner row, so it will not be
   in the account's list. Since the integration (11 November), `licence trial start <builder> <deployment>` writes one (`how = 'admin'`)
   for such a server, as the trial now reads its servers from this table. Done when: `deployment add --owner <account>` (or `pairing own`)
   writes one without a trial too.
5. **Not run yet.** The tests (fleet's two files, and the agents repository's `pair` against a stand-in) were written on 11 November and
   wait for the owner's one test pass; no fleet is hosted, so no real install has paired. Done when: the first paired server's heartbeat is seen on a hosted fleet.

## D92 — A release's Guard requires the licence; the builder's trial: what is left (11 November 2026)

Owner: Guard `adapters/boundaries/guard`, fleet `apps/fleet` ([ADR-0070](adr/0070-guard-requires-the-licence.md)); the
agents repo's side is its branch `lease-required-11nov`. Plan decision 39, checkpoint item 14c.

1. **Not run.** Every test of this change was written and not run (the owner's instruction of 11 November: all branches'
   tests run once on the integration branch): `tests/licence.rs`, `tests/licence_required.rs`, `tests/licence_format.rs`
   and the unit tests in `src/licence.rs`; fleet's `test/trial.test.ts` and `test/daily.test.ts` (one line). Trigger: the
   integration run. Done when: they pass there, with the test key built in
   (`GEO_GUARD_LICENCE_KEYS=$PWD/adapters/boundaries/guard/tests/fixtures/licence-test-key.txt`, and `--features
   test-hooks` for `licence_required`).
2. **No production-keyed binary has run.** The release's two builds (`build-linux.sh --guard-image-keys`) and the smoke
   test's step 3b were written and checked with `bash -n` only; the production rules ran only through the `test-hooks`
   override on the test key. Trigger: the paid release (plan item 16). Done when: the image built with fleet's key passes
   the smoke test, step 3b included, and `GET /admin/licence` shows `"build": "production"` and `"test_key": false`.
3. **The pairing endpoint's call.** Branch `install-11nov` leaves a `trialLease(account, server)` option with a stand-in.
   Wire it as `trialLease: (account, server) => billing.licence ? billing.licence.issueTrialLease(account, server).lease : null`
   (a `TrialError` is caught there and logged). Trigger: merging both branches. Wired on the integration branch (11
   November). The lease's one place on the server is `state/licence/lease` (the kept, checked lease Guards mount;
   `<server>/fleet/lease` is only ops' inbox for heartbeat answers): `init --pairing` checks the trial lease and keeps it
   there before anything starts, and by hand `geometer licence lease <file>` does the same. Done when: a test pairs,
   deploys a shop, and sees the shop listed by the next heartbeat's lease (the Docker proof, not run).
4. [x] **Two schema 12s.** Done on the integration branch (11 November): pairing is schema 12, the trial 13 (`trials`,
   `trial_shops`), the paper signers 14; both downgrade tests drop every new table, children first. `trial_servers` is gone:
   a trial covers every server its account owns in `deployment_owners`, and `licence trial start` writes the owner row
   (`how: admin`) for a server made by hand. What it was: `install-11nov` adds `server_pairing_codes` and `deployment_owners` as schema 12; this adds the
   trial's three tables as schema 12. Whichever merges second renumbers to 13 (and `test/daily.test.ts` drops all five).
   Then `trial_servers` partly repeats `deployment_owners` (a server's account): keep the trial's own table (a server can
   be paired without a trial, and the trial records which servers joined it) or derive it, one source of truth either
   way. Done when: one schema order and no account recorded twice for a server.
5. **A lapsed lease on a Guard in front of a builder's own API refuses nothing.** The wind-down's lists the bundle writes
   name the templates' operations only (`create_link`, `insert`, `send`); no licence (decision 2) refuses everything,
   but a lease that lists the shop and has run out does not reach an own API's operations. Trigger: the first own agent
   on a lapsed lease. Done when: the bundle writes a wind-down list per own API (from its reviewed spec's write
   operations), with a test.
6. **What a builder can still edit.** The block's `shop` (Guard cannot verify it: naming another shop the lease
   covers gets new work through; the bundle writes it equal to the top-level `tenant`, so a production-build check of
   that equality would close the plain edit, and a builder would then have to change the tenant too), its
   `owner_numbers` (sends to those numbers pass in no licence and the final stop), and its lists (a lapsed lease then
   refuses less). Shadow mode refuses nothing, policy included. The
   downloads' keyless `geo-guard` in an image of the builder's own, with the bundle's checks edited, runs a shop with no
   lease. Each is a deliberate edit of the open bundle or of `guard.toml`, against the image's terms; the bundle README
   says so. Trigger: evidence of it in fleet's heartbeats (a shop reported with no lease listing it). Done when: the owner
   decides whether fleet should alert on that.
7. **Operators' shops and enterprises.** An Operator's shop on Geometer's server needs a plan before the release's image
   runs there (no trial for Operators). An enterprise running the image for its own tools has no lease. Trigger: either
   happens. Done when: Geometer's server's shops have plans at go-live, and enterprises get a keyless image or a lease.
8. **The trial's terms are the owner's open decision** (30 days, 3 client businesses, once per account,
   `TRIAL_TERMS` in `apps/fleet/src/trial.ts`). Done when: the owner confirms or changes them there.

## D93 — The public list of paper signers: what is left (11 November 2026)

Rationale: plan item 17b and decision 40 (signers named on /verify by default). Affected code: `apps/fleet/src/paper-signers.ts`,
`paper-signers-api.ts`, `cli-signers.ts`, schema 14 in `store.ts` (13 on its branch), one line each in `server.ts`, `service.ts` and `cli.ts`; the agents repository's
`modules/report/summary.ts` and `summary-sign.ts`. Owner/gate: plan items 13 (fleet hosted) and 18 (the site deployed).

1. **The servers' claims: built, not run.** Since the agents integration of 11 November the bundle's deployer (it holds `secrets/panel/signing_key` and the
   deployment key) sends `signerClaim(key, deploymentId)` when it starts and once a day (agents `bundle/lib/signer-claim.ts`, `apply.ts` `runDueJobs`), and
   the owner's WhatsApp report is signed with the same key where the runtime can read it. Done when: a Docker proof sees the key in `GET /v1/paper-signers`.
2. **The account page has no switch for the opt-out.** Today a person asks (hello@geometer.dev) and the admin runs `signers named <account> no`. Trigger: the
   account page's next change (item 18). Done when: a fleet route behind fleet's token sets `paper_signer_names` for the signed-in account (`set_by: account`)
   and the page shows the choice.
3. **/verify depends on fleet being up.** The page fetches the list from fleet; if fleet is down the page cannot say who signed. Trigger: fleet's first outage
   seen from /verify, or the site moving the list to its own origin. Done when: fleet also writes the list, when it changes, to one public document (a
   Firestore document readable by anyone, or a file on the site's hosting) and the page falls back to it.
4. **Withdrawn keys disappear.** A withdrawn key leaves the list, so papers it signed before it was withdrawn stop checking as genuine too. Trigger: a key is
   withdrawn for a reason other than loss (a server handed on). Done when: the list carries `until` for a withdrawn key and the page judges a paper by its
   period against it.
5. **A server that changes hands keeps its key.** Fleet shows the old key without a name, but the new owner's papers are still signed with it until the server
   mints a new one. Trigger: the first handover of a server. Done when: the handover (or the deployer, when the owner changes) withdraws the key and mints a
   new one.
6. **Not run yet.** `test/paper-signers.test.ts` and the changed `test/daily.test.ts` and `test/badges.test.ts` were written on 11 November and wait for the
   owner's one test pass.

## D94 — The identical call after a no: what is left (12 November 2026)

Rationale: the owner's decision of 12 November 2026, [ADR-0061 addendum](adr/0061-approval-by-several-named-people.md#addendum-12-november-2026-the-identical-call-after-a-no-is-refused-the-owners-decision).
Affected code: `adapters/boundaries/guard/src/engine.rs` (`hold_for_approval`, `denied_reply`), `store/{mod,sqlite,pg}.rs` (`denied_since`).

1. **No undo of a mistaken no for 24 hours.** A person who denied by mistake cannot have the identical call asked again until the day is up. Trigger: the
   first owner who asks to take a no back. Done when: an admin route (`POST /admin/approvals/{id}/reopen`, an approver of the request's role) marks the denied
   request withdrawn, `denied_since` skips withdrawn ones, and the relay offers it to the owner in words.
2. **The window is fixed at 24 hours.** Trigger: a shop or a company asks for another. Done when: the bundle carries it beside `approval_ttl_seconds`, the
   compiler bounds it, and `until_ms` reads it.
3. **Not run yet.** `tests/approvals.rs` (one new test, two changed) and `tests/compile.rs` (one changed) wait for the owner's one test pass; only `cargo check -p geo-guard --tests` was run.
   The agents repository's tests that use the real Guard binary (its crash test, `approvals-guard-binary.test.ts`) need a geo-guard built from this branch.

## D95 — A shop that pays its own WhatsApp: what is left (12 November 2026)

Rationale: plan decision 42, item 11c. Affected code: `apps/fleet/src/{schema,registry,billing,meter,invoice,store}.ts`.

1. **Days before the flag are not charged.** Fleet reads only the current flag, so WhatsApp days that were closed before a shop first said it pays its own are never settled. Trigger: a shop that switched route mid-pilot. Done when: the settlement reads the date the payer changed (`shop_wa_payer.changed_at`) and charges the days before it.
2. **No panel or account-page wording yet.** Only the cost view, the invoice and the CLI say "not ours". Trigger: an Operator asks why a shop has no WhatsApp charge. Done when: the account page shows the same sentence.
3. **Not run for the whole repo** beyond fleet's own suite; the bundle must send the flag (agents branch `gupshup-selfserve-12nov`), and fleet is deployed first.

## D96 — Open joining for local Operators, their limits and the pilot's free months: what is left (14 November 2026)

Rationale: plan decision 53 (workspace `docs/plans/release-flow-gaps.md`, batch 1, phase A). Affected code: `apps/fleet/src/{partner-programme,panel-ticket,auth-api,registry,accounts,partner-cards,invoice,summary,config,store,cli-billing}.ts`; ADR-0071.

1. **An Operator's shop still needs the owner's `shop plan`.** The panel on the Operator server knows who set a shop up; fleet does not, so the lease lists the shop only after the owner gives it a plan by hand (where the live-shop limit and the free months apply). Trigger: Operators set up shops without the owner. Done when: the Operator server's deployer claims a new shop for the Operator who set it up (deployment key, Operator id from the panel account's `fleetPartner`), and fleet gives it a plan under the same checks.
2. **The panel hears of a pause only when the Operator's session ends** (at most 12 hours, or at once with the server's `geometer panel signout`). Trigger: a pause that must bite at once. Done when: the heartbeat answer to the Operator server lists its paused Operator ids and the panel refuses their sessions.
3. **No self-serve payment.** The free months waive the plan fee only; extra messages and WhatsApp still come from a balance that only the admin can top up (`recharge`). Trigger: an Operator's first shop goes past its allowance. Done when: the account page offers a recharge from fleet's order, signed in as the Operator.
4. **No admin HTTP routes for the pause, the limit or the pilot list** (the command line has them). Trigger: an admin page. Done when: `PUT /v1/partners/{id}/controls` and `GET /v1/pilot` exist behind the admin token.
5. **The terms text lives on the website**; fleet keeps only its version. A version change in the config without the page's new text makes every join say "the terms changed". Done when: the deploy checklist changes both together.
6. **Not run** beyond fleet's own suite: no deployed fleet, no real Firebase phone sign-in, no Operator server; the website's join form and "Open your panel" are phase B.
7. **Care badges that need new records** (decision 54): Fixed within a day (the owner's "Something wrong" message with its resolved time), Tuned when asked (a settings change entered with the owner's request) and Brought by the street (a per-service count of customers from "Ask your street"). Done when: each record exists and its badge reads it.
8. **The website's side of both roles** (phase B): the account page reads `roles`, offers "I also build agents" (`POST /v1/me/builder`) and shows the merged summary; its `FleetSummary` model gains `freeShops`, `paused` and `liveShopLimit`, and the badge names change with fleet's.


## D97 — A project inside an ignored folder of an outer git repository (15 November 2026)

Geometer lists a project's files through `git ls-files -co --exclude-standard` run in the project's folder (adapters/discovery/manifests/src/util.rs, `snapshot_files`). When the project sits inside a folder that an outer repository's `.gitignore` ignores, every file counts as ignored, the list is empty and the build context is missing, so the check ends "could not run". Found when the R13 release scripts copied their fixtures into `.geometer/r13-work` (ignored by the monorepo); the scripts now give each copy its own `git init` (commit 8fa24246).

1. **Not fixed in the engine.** Trigger: a person or Operator keeps a project inside an ignored folder of another repository. Done when: `snapshot_files` falls back to the bounded walk when the git list is empty or the project folder itself is ignored by an outer repository, with a test, and a plain-words line says which listing was used.


## D98 — The faster release (15 November 2026): what is left

The release of 14 to 15 November took about six hours; the changes are in [Explanation, "A faster release"](Explanation.md#a-faster-release-15-november-2026),
the runbook's "At a glance" and ADR-0066's addendum. What is not done or not verified:

1. **The runner-built Linux binaries have never run.** `qual.py release-build` / `release-collect`, `task.py`'s `release_build` and
   `release.sh --linux-prebuilt` were written and unit-tested for planning and job specs only (no GCP job was allowed). First-run steps:
   (a) `python3 tools/gcp/qual.py image --yes` (now one amd64+arm64 image, about 30 minutes; a new image tag gates every submit; escape in the runbook's "At a glance"; the Dockerfile gained cargo-deny 0.20.2, cargo-about 0.9.2, cargo-cyclonedx 0.5.9; if the image
   build fails on one of them, pin another version or drop it and keep `notices.sh`'s own `cargo install`); (b) `qual.py release-build --commit
   <the release commit> --yes` for the release commit, then `status`, `release-collect`, `cleanup`; (c) the aarch64 task runs on a native Arm VM (`t2a-standard-8`; `GEO_GCP_ARM_MACHINE=c4a-standard-8` after a C4A_CPUS request). **Untested, and the
   riskiest part:** Batch publishes no Arm image, so the job boots `projects/debian-cloud/global/images/family/debian-12-arm64` and installs `docker.io` in its boot
   script; whether Batch's agent runs on that image and accepts the T2A machine type is only known from a first run (if not: `--arm-mode qemu`, which registers qemu
   with `tonistiigi/binfmt` on the x86 VM, or the Mac build of aarch64). The multi-architecture image build (buildx in Cloud Build, arm64 half under qemu: apt,
   rustup, downloads, no compiles) is untested too; the Arm image has no notice tools and takes the notices from the x86_64 task (`fetch_notices`, waits up to 40 minutes); (d) build the same commit on the Mac and
   compare the file lists, `geo --version`, `geo bundle verify`, the keyed `geo-guard`'s `/admin/licence` and the Guard smoke test; the
   digests will differ. Done when: one release was built this way and compared. Until then the Mac build stays the default of anyone in doubt.
2. **The two cases moved to the runner have not run there** (`R0-clean-build-without-donors`, `R13-licenses-notices-sbom`). If one fails for a
   reason of the platform, put its line back under `[local]` in `tools/gcp/case_placement.toml`.
3. **The timings are estimates, and miss the target.** "About 2 hours 50 minutes to the owner's go" (2 hours 30 with overlap; the owner's target was 1.5 to 2 hours) adds the planner's numbers and guesses for the Mac (the
   candidate build at the release window's speed, the Docker proof at 1, 5 and 10 shops, which has not been timed). Done when: a release
   records the real minutes per step in the runbook.
4. **The quota is requested, not measured.** Read on 15 November 2026 in geometerlabs-qual, us-central1: global `CPUS_ALL_REGIONS` **12** (the owner's request for 40 was not yet granted: one 8-CPU VM at a time, so a release's two build VMs need it), regional `CPUS` 200, `N2_CPUS` 200, `IN_USE_ADDRESSES` 8, `T2A_CPUS` 96 (enough for the Arm build, no request needed), no `C4A_CPUS` entry. `planner.py` assumes 40. The regional `CPUS`, `N2_CPUS` and `IN_USE_ADDRESSES` limits were measured only in the old project and must be read in geometerlabs-qual. With less, Batch leaves VMs `SCHEDULED`; `--parallelism` lowers the count.
5. **Candidates are built twice on the Mac** (R13's `rc2` in `.geometer/r13-work` and the macOS release file from the same tree, in separate
   target directories because `rel.py` must never share artifacts between two source trees). The release build's tree is the same tree as
   rc2's, so a shared target directory could save most of one build (about 10 minutes at the release window's speed), but it needs `geo
   --version` and the commit stamp checked after the second build, since the candidate name enters through an environment variable. Not done:
   it touches what an installer proves. Trigger: the Mac build measured above 15 minutes.
6. **Cases for the owner to decide** (ADR-0066's addendum, last table): `R11-inprocess-live-independent` (13.7 VM minutes), `R2-independent-repos`
   (3.8), `R13-explore-performance` (2.9 on the Mac, asserts timings on a throttled machine).
7. **`precheck.sh`, `release.sh` and the other `.sh` files of `tools/release` are inputs of the R13 cases and of the candidate cache key**: any later
   edit of them stales those cases and rebuilds the candidates. (`precheck.sh` could move to `tools/gcp` to avoid that; it was kept beside the other release tools.)
8. **The first gate after merging this branch is a full one**: the edits to `tools/release/*.sh`, `check_version.py` and the case lists
   change the R13 cases' digests and the candidate cache key (`rel.tree_key` hashes the `.sh` files), so that gate does not show the
   steady-state time.
9. **Images on the release VMs, early checks and the proof rule (15 Nov 2026) are all untested until the next release.** First-run steps: (a) the owner runs
   `GEO_GCP_PROJECT=geometerlabs-qual tools/gcp/bootstrap.sh` (creates `geometer-release-staging`, 30-day cleanup, writer binding; it reads the project first, the
   dry run showed the two commands); (b) a `docker buildx create --driver docker-container` builder on a Batch VM (pulls moby/buildkit) and the OCI pushes to
   Artifact Registry by the VM's metadata token (`registry_login`): if the builder cannot reach the registry, the image step fails after the binaries and
   `release-collect` shows nothing, so build the images on the Mac (section 5 fallback); (c) `guard-image-smoke.sh` on the Ubuntu runner container (needs `shasum`,
   python3, `id`, bind mounts at the same path on the host) and the new `/admin/licence` check (the admin token injected into the template's `[[admins]]` entry, read
   with `wget` from a sibling container on the Guard's network namespace); (d) `installer-container-check.sh`; (e) `crane copy` by digest to ghcr.io and
   `ghcr_index.py --digest` (new; refuses anything not already there as that OCI manifest): run it once against the new package versions with `--dry-run`
   before the go; (f) `early-checks.sh` (the export and clone use the same commands as section 6 had, but never ran from a script; it commits in
   `geometer-verify` as Geometer); (g) the core-set phases of the proof, their duration and `same-as-last.ts` against a real `results.json`; the rule's unit
   tests pass (`node --test bundle/test/proof-provenance.test.ts`). The registry layer cache for the CI image (`--cache`) is untested too.
   Not done: the CI image's `geo ci` check on the refund sample stays a Mac step (§6); the model gateway image's push to ghcr.io still needs the owner's yes for the new package.
10. **A numbering note**: this entry and Explanation, "A faster release" were numbered on a branch beside other sessions' branches; renumber on merge if
   another D98 landed first.

## D99 — `R13-recovery` once failed `corrupt-after-rerun-all-evidence-verifies` (15 November 2026; fixed in the check, one product question left)

During the 0.1.0-alpha.3 release the check failed once; the doctor said "1 evidence file(s) found damaged earlier are set aside" instead of "All N stored evidence files match their fingerprints". Two earlier runs passed.

**Cause (observed, 15 Nov 2026, on the first run with the victims printed).** The check damages the first two objects of the first problem's trial, ordered by digest, so the pair differs every run. The doctor keeps an object "set aside" until the same bytes are published again. The rerun reproduces a `model_tape` byte for byte (it came back), but not `effect_receipts` (it carries a time or an id): a new object takes its place and the old digest stays listed. A run that damaged the receipts therefore ended with one set-aside file and the "found damaged earlier" text; a run that damaged other kinds ended with "All N match". It was chance, not a race and not shared state.

**Fix (`tools/release/recovery_check.py`).** The check still damages two stored files, requires the doctor to find and quarantine them, and reruns. After the rerun it now requires: the doctor exits healthy; every object still set aside is one of the two damaged here, and the doctor's text counts them; and every file in the store matches its fingerprint, checked by Python independently of the doctor. The case's detail now names the damaged kinds and anything still set aside.

**Left (a product question, not changed).** A quarantined object that nothing references any more stays listed as "damaged earlier" until `geo gc` or retention removes it, though the person has already rerun the check. Whether the doctor should stop listing such objects is for the owner. Trigger: a person who reruns a check and still sees the "set aside" line in `geo doctor`. Done when: the doctor drops unreferenced quarantined objects (with a store test), or the owner decides the line stays.

## D101 — R13-recovery: the corrupt scenario's 60-second check sometimes finds no problem (15 November 2026)

**Seen.** In 1 of 6 runs of `tools/release/recovery_check.py --only corrupt` (while D99 was being fixed), `corrupt-baseline-check` failed with "completed 0 problems", and the scenario then stopped with an `IndexError` at `trials[0]`, because it had no problem's trial to damage.

**Why it matters.** The scenario needs a found problem to damage its evidence. With none, it tests nothing after the baseline, and the IndexError hides the real reason.

**Not done.** The cause is not studied: the 60-second budget on the sample project may be too short on a loaded machine, or the search may not reach the fault every time. Revisit when: the next release gate's R13-recovery run. Done when: the scenario either always gets a problem (a longer budget, or a project whose fault the first trials find) or reports "no problem to damage" as its own failed case without an exception, and 10 runs in a row pass.

## D100 — "Partner" to "Operator": what was left (16 November 2026)

**Left on purpose, by kind.**

- **Identifiers (Layer B).** The `partners` table and its columns, `partner_id` and the other `partner*` names in code, the routes (`/v1/partners`, `/v1/me/partner`, `/v1/partner-cards`), the CLI words (`partner add|list|show|pause|resume|limit|whatsapp`, `--partner`, `--kind partner`), the config section `partners` and its keys, the Terraform names (`partner_server`, `partner_panel_url`, `enable_partner_server`, the `partner` deploy label), the `/partners` page path, the `group: partners` front matter in `docs/user/` and the `kind` value `partner` in JSON answers. Trigger: the data migration that renames them, with the owner's go.
- **Dated records.** `docs/adr/` (for example ADR-0071 `partner-panel-signin-ticket`) and `docs/design/` are unchanged, as are the dated price lists `apps/fleet/prices/` (the `partner` word there is in notes of a signed, hashed list). Trigger: none; they record what was decided.
- **Legal text people accepted.** The Operator terms text lives in the public-web repository, not here; fleet only holds the `terms_version` label (config key `partners.terms_version`), which must not change without a new version. Trigger: change with the next terms version, with the owner's approval.
- **WhatsApp templates.** `apps/fleet/whatsapp-templates.json` is unchanged: the submitted bodies of `geometer_alert_opened`, `geometer_alert_recovered` and `geometer_licence_notice` (and their `_hi`, `_ml`, `_kn` versions) do not use the word; only two `used_for` notes (for `geometer_alert_opened` and `geometer_licence_notice`) still say "partner". Trigger: the next template submission.
- **Terraform resources.** The description of the network firewall and the monitoring alert text in `deploy/infrastructure/modules/network/main.tf` and `modules/monitoring/main.tf` still say "partner server", so that no resource changes in place. Trigger: the next Terraform apply the owner runs anyway.
- **Rust comments and messages on the other "operator".** The ledger's operator role (`crates/geo-evidence`), Guard (`adapters/boundaries/guard`), the model gateway and `tools/gcp` still say "operator" in comments and in a few error messages (for example "an operator token is required", "only the operator may manage who has access"). They mean the person who runs the server and are not the Operator role. Rewording them touches Rust strings and their tests. Trigger: the next change to those crates, or if the two meanings are confused in practice.
- **Other companies' meanings.** "Design partner" (`docs/user/privacy.md`, a Deferred trigger), "Gupshup ... partners" in a price source address, `qualification/` fixtures.

## D102 — A Guard that panics says `sent: no` (25 November 2026)

**What.** When a handler panics, the transport (`adapters/boundaries/guard/src/transport/mod.rs`, `serve_request`) answers 500 with
`guard_error(500, "deny")`, which reads `code: refused, sent: no, retry: no`. The comment there says the truth: the call "is not known to have been decided
or sent". A panic before dispatch (the one fixed on 25 November, Explanation "A call carrying Kannada or Hindi text ...") did send nothing. A panic after
dispatch would also claim `sent: no`.

**Why left.** The fix of 25 November removed the panic that was hit. Changing what a 500 says changes what the agents' runtime does with it: `unknown`
means "do not repeat", which is a product decision. Not a quick fix to slip in.

**Owner.** geo-guard (R15).

**Revisit when** another panic is found in a Guard handler, or before the next Guard release.

**Acceptance.** A test-hooks panic injected after dispatch answers `sent: unknown, retry: do_not_repeat` (or the Guard records an outcome-unknown decision
it can reconcile), and a panic before dispatch still answers `sent: no`.

## D103 — The Docker proof cannot run its in-container probes since the Go runtime (9 December 2026; gate exception for 0.1.0)

**Seen.** During the 0.1.0 release the full Docker proof (`agents/bundle/test/proof/run.ts`) passed its prerequisites, the refused-deploy checks and "24 of 24 limits proven to bite", then 49 checks ended `DID-NOT-RUN` with `exec: "node": executable file not found in $PATH`.

**Cause.** The harness, not the product. `nodeEval` (`run.ts` line 93) runs `node -e` inside the shop's runtime container for 25 probes (network reach, model and WhatsApp calls through the Guard, tool calls). Since the shop runtime moved to Go (decision 61), that container has no Node, so those probes cannot start.

**Decision.** The owner chose (9 December 2026) to release 0.1.0 with this recorded as the gate exception for the Docker proof, and to fix the harness after the release. Every other gate case passed (run `q-26d521b-1209050445` and the local shard).

**Done when.** The in-container probes use a tool the Go runtime image carries (or a small probe sidecar on the shop's network), the full proof passes with no `DID-NOT-RUN`, and its `results.json` is kept for the next release's same-as-last rule. Revisit before the next Agents release.

## D104 — Two gate cases fail on the GCP runner but pass on the Mac (9 December 2026)

**Seen** in run `q-26d521b-1209050445`; both cases were run on the Mac with `geo-qual run --case` and passed.

- `R0-clean-build-without-donors`: `first_run_cli` runs `get.sh` as root inside the runner container, and `get.sh` refuses root. Fix: run that step as an ordinary user (as `installer-container-check.sh` now does, commit `609db6be`).
- `R10-app-services`: `geo-host procs::tests::a_live_process_is_seen_with_its_arguments_and_a_gone_one_is_not` fails on the Linux runner. Cause not studied (process listing in the container differs from macOS).

**Done when.** Both cases pass on the runner, or the planner places them on the Mac shard with a stated reason. Revisit before the next release gate.
