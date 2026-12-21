# Implementation explanation

Updated: 28 September 2026. Scope: R0–R3 foundation and explicitly identified R4
work in progress. This is a source walkthrough, not a fresh qualification run.
[The ledger](../qualification/status.toml) owns status; the
[workspace architecture](../../docs/engine/architecture.md) describes the target system.

## 1. Repository and evidence boundaries

The Cargo workspace contains the native CLI, host, contracts, reference semantics,
artifact store, discovery adapter, environment subsystem and qualification tools.
The foundation was committed through R3 (`8b696b6`). Existing dirty R4 additions
must not be mistaken for already qualified features.

[The donor-reference check](../tools/donor-reference-check.sh) prevents product source
from depending on sibling donor checkouts. Documentation/provenance can name history;
ports require a provenance record and new evidence. Workspace documentation ownership
is recorded in [ADR-0001](adr/0001-documentation-ownership.md).

## 2. Contracts and reference semantics

[core.toml](../contracts/schemas/core.toml) is the contract source.
[contractgen](../tools/contractgen/src/main.rs) generates Rust, TypeScript and Python
bindings. The handwritten [value implementation](../crates/geo-contracts/src/value.rs)
and [codec](../crates/geo-contracts/src/codec.rs) supply portable values and canonical
encoding. Large integer representations and absent/null distinctions must survive
language boundaries; changing generated files independently breaks that contract.
See [ADR-0002](adr/0002-generated-contracts.md).

[Framing](../crates/geo-contracts/src/framing.rs) bounds protocol messages, while the
[session guard](../crates/geo-contracts/src/session.rs) handles command ordering and
stale/duplicate identities. This controls protocol commands, not remote payment or
email idempotency. Observation phases distinguish dispatch, completion, commit,
abort and unknown outcome.

[Reference models](../crates/geo-reference/src/model.rs) and the
[history interpreter](../crates/geo-reference/src/history.rs) provide a small,
independent comparison target. Their finite semantics do not establish control over
real application scheduling. Relevant evidence cases are in
[r1.toml](../qualification/cases/r1.toml), including codec parity, generated bindings,
reference semantics, artifact publication and core purity.

The protocol is `geo/2` (R4a). Observation, Envelope and Decision carry a tagged
`ExecutionContext` (test trial, or production session fenced by policy generation and
never reset) instead of a bare trial id. The [compat readers](../crates/geo-contracts/src/compat.rs)
migrate `geo/1` records to test-trial contexts only; a standalone geo/1 observation keeps
its generation absent, which the session guard refuses to fence. TypeScript and Python
implement the same migration against the shared `migrations` vectors.

Other R4a records, each with shared or Rust tests:

- `PrincipalContext` separates workload, delegated user, tenant, issuer and scopes from
  the correlation actor; `asserted` identities (e.g. from tool arguments) carry no authority.
- `ToolContract`, `ActionIntent`, `ActionAttempt`, `EffectReceipt`: the
  [intent module](../crates/geo-contracts/src/intent.rs) derives `intent:<sha256>` from a
  contract's declared key fields scoped by tenant, provider account, tool, operation and
  semantics version. Argument equality never merges calls; no key means deduplication is
  unsupported. The same ids are derived in all three languages (`intents` vectors). A
  receipt cannot claim `proven` unless the contract has an independent receipt lookup.
- `RuleVersion` pins a `RuleMeaning` by digest; `RuleBinding` states per-mode support.
  [geo-rules binding](../crates/geo-rules/src/binding.rs) supports Explore only; Guard
  and Prove bindings are explicitly unsupported with family-specific reasons.
- Secrets: [redact](../crates/geo-contracts/src/redact.rs) classifies credentials; the
  plan replaces project-declared ones with `${geo-secret:<id>}` and `SecretRef`s. Values
  live in a per-instance 0600 file under the host home, resolve only when a container
  starts, and are deleted at teardown. Recipe test credentials stay literal.
- `EndpointPolicy` on `SandboxSession`: [endpoint decisions](../crates/geo-contracts/src/endpoint.rs)
  match hostnames only (IP literals fall to the default) and `safe_test_claim` refuses open
  discovery, non-deny defaults, live tools and a live model broker with non-simulated tools.
  Recorded policies reflect what the sandbox network enforces; no per-host egress
  enforcement exists yet.

## 3. Durable local state

[geo-artifacts](../crates/geo-artifacts/src/lib.rs) stores lifecycle metadata and
references in SQLite and immutable evidence in content-addressed files. Publication
writes a temporary object, syncs it, checks its digest, renames it into place and
only then records its metadata reference. Reconciliation handles partial writes,
orphaned objects and missing/corrupt evidence after interruption.

[Crash tests](../crates/geo-artifacts/tests/crash.rs) exercise process aborts at
publication boundaries. The recorded evidence is on APFS, not a claim about arbitrary
filesystems or power loss. The SQLite lifecycle event table is not a signed,
tamper-evident production action ledger. See
[ADR-0003](adr/0003-local-artifact-publication.md).

## 4. Discovery, execution and shell sessions

[Manifest discovery](../adapters/discovery/manifests/src/lib.rs) produces modules,
targets, source facts, ambiguities and capability gaps.
[The CLI](../apps/cli/src/main.rs) delegates to host services; it is not a separate
orchestrator. `geo run` executes the project's existing tests, rather than performing
the planned agent state-space exploration.

[The run service](../crates/geo-host/src/run.rs) groups targets by toolchain,
prepares dependencies, creates sandboxes, applies deadlines, imports results and
records incomplete work. [Result importers](../crates/geo-host/src/results.rs) retain
runner-specific outcomes where supported. Exit-status-only runners remain gaps;
a killed process may not have written its result report.

[Sandbox ownership](../crates/geo-host/src/sandbox.rs) and the
[session controller](../crates/geo-host/src/session.rs) own application processes.
The interactive shell runs inside its container. Detaching a client leaves the
session running; stopping the session removes its container/processes. Workspace
changes are tracked separately from the starting revision. A terminal transcript
is discovery evidence, not a replayable workload.

Shell discovery currently uses open network to permit interactive setup. Campaign
execution applies its declared network policy. The new agent-testing endpoint policy
and secret handling are still required; an open shell is not a safe live-tool test
boundary. R2 evidence covers one host/runtime combination, and containers are not
claimed as a hostile-code sandbox. See [R2 cases](../qualification/cases/r2.toml).

## 5. Service environments and reset

[geo-env planning](../crates/geo-env/src/plan.rs) resolves Compose/configuration and
repository evidence into logical service identities, recipes and connection bindings.
Two services of the same kind retain distinct identities. Unsupported/opaque services
keep their observation and reset limitations visible.

[Recipe definitions](../crates/geo-env/src/recipes.rs) and
[the runtime](../crates/geo-env/src/runtime.rs) use Rust Testcontainers for startup.
Ownership labels and host reconciliation manage resources beyond a provider handle's
lifetime: `geo env up` must outlive its invoking command, and process crashes cannot
rely on destructors. [ADR-0004](adr/0004-environment-lifecycle-and-reset.md) records
that implementation choice.

The reset barrier stops application work, resets participating services, recreates
application processes and verifies the declared projection before permitting a new
trial generation. Targeted reset needs equivalence evidence; recreation is the
fallback. Construction-based verification is distinct from comparing observable
state. Neither establishes reset of an unobserved external provider.

[The image ledger](../crates/geo-env/src/images.rs) tracks images pulled by Geometer
for cleanup. Do not delete unrelated images. The current user policy removes pulled
images after use, so cold re-pull cost is expected. The environment resolver records
its image only when Geometer pulled it, including a retry after another run removed
the image between inspection and container creation. A pre-existing resolver image
is not claimed or removed.

[R3 cases](../qualification/cases/r3.toml) include planning, live environment reset,
CLI recovery, the mixed-language voting app and an authorized service-backed test
application. Postgres, Redis/Valkey and RabbitMQ have recorded live evidence. MySQL
and WireMock do not yet have equivalent live qualification. Readiness, migration,
topology and reset limitations are detailed in the ledger and [Deferred](Deferred.md).

## 6. Agent slice: tool world, observation, rules and replay (R4)

The retained Postgres-wire gateway, observer snapshots and row rules are described in
[ADR-0005](adr/0005-r4-work-in-progress-disposition.md). The agent slice adds a
controlled tool world ([ADR-0006](adr/0006-tool-world-and-recorded-models.md)):

- **Declaration.** `.geometer/tools.toml` names each tool the application calls (hosts,
  account, operations with REST routes and/or MCP tool names, intent keys, idempotency,
  receipt lookup) and each model endpoint. [tools.rs](../crates/geo-env/src/tools.rs)
  turns it into `ToolBinding`/`ModelBinding` records on the plan. Live bindings are refused.
- **Doubles and gateways.** The gateway binary also runs stateful payments/email doubles
  ([double.rs](../adapters/boundaries/gateway/src/double.rs)) with an effect ledger,
  idempotency keys, receipt lookup, an approval authority and an MCP server, and a
  scripted model stand-in ([model.rs](../adapters/boundaries/gateway/src/model.rs)). Each
  sits on an inner network behind an [HTTP gateway](../adapters/boundaries/gateway/src/hgw.rs)
  that carries the application's hostnames as network aliases on the trial network.
- **Observation.** The HTTP gateway reports each call as dispatched, then completed or
  unknown (reply never delivered), with redacted arguments; MCP JSON-RPC is mapped to
  contract operations, and cancellations are linked to their attempt. Effects are read
  from the doubles' own ledgers around the gateway (`Env::receipts`), so a tool's reply is
  never the only evidence of a commit.
- **Models.** In record mode the gateway forwards to the stand-in and keeps a tape keyed
  by canonical request digest and occurrence; in replay mode there is no upstream at all
  and an unmatched or incompletely recorded request is a reported divergence.
- **Rules.** [geo-rules](../crates/geo-rules/src/lib.rs) adds `at_most_once_effect` (per
  ToolContract intent, differential-tested against the reference interpreter) and two
  per-call families in [calls.rs](../crates/geo-rules/src/calls.rs): argument allowlists
  and call-bound approvals. The gateway calls the same `decide_call` before dispatch (the
  sandbox Guard, shadow or enforce); Explore applies it to committed receipts afterwards.
  [activation.rs](../crates/geo-rules/src/activation.rs) keeps candidates out of CI and Guard
  until an accepted review of the exact digest. The at-most-once template is now one source
  of the R8a pipeline (section 8).
- **Discovery.** [agents.rs](../crates/geo-env/src/agents.rs) finds agent services from
  manifests and source (SDKs or wire calls), their MCP clients and configured endpoints,
  and reports endpoints no binding covers. It starts nothing; `geo env plan --agents`
  prints it without provisioning.
- **Surfaces.** [explore.rs](../crates/geo-host/src/explore.rs) runs declared tasks
  (`.geometer/tasks.toml`) under declared rules (`.geometer/rules.toml`) plus candidate
  templates, recorded through the campaign lifecycle. It began as a fixed plan (a
  baseline and one lost-reply trial per reachable effectful operation); it is now a live
  search over held tool calls and lost-reply faults (section 13). `geo replay` repeats a finding from a clean
  reset with its tape; [open.rs](../crates/geo-host/src/open.rs) serves the same store on
  loopback (since R10 the authenticated workspace of section 14).

- **Independent agents.** Projects Geometer must not modify are read in place with a
  declarations directory standing in for `.geometer/` (`--declarations`,
  [ADR-0010](adr/0010-external-declarations.md), [decl.rs](../crates/geo-host/src/decl.rs)):
  its Compose file is the environment model with the project as project directory, and a
  Dockerfile the project lacks comes from it. The enrolled agent corpus
  ([agents.toml](../qualification/corpus/agents.toml), declarations under
  [applications/agents](../qualification/applications/agents)) is exercised by
  [agent_corpus_run.py](../tools/agent_corpus_run.py): static discovery and import on every
  development entry, live explore and conversation workloads on the two tiny-agents
  implementations (TS and Python MCP hosts driven through their documented `Agent` API),
  and live explore of two domain agents against the recording HTTP double (section 15);
  failed onboardings are read statically with their reason.

SQL observation remains one evidence source among several; the refund slice needs no
database. Remaining limits are in the R4 ledger gaps and [Deferred](Deferred.md).

## 7. Workloads and composition (R5)

Decisions are in [ADR-0007](adr/0007-workloads-and-composition.md).

- **Model.** [geo-workloads](../crates/geo-workloads/src/lib.rs) is pure: graph
  validation and dependency waves, input resolution (`path.`, `query.`, `header.`,
  `cookie.`, `body.`, `input.` paths assembled into a request), deterministic
  [generators](../crates/geo-workloads/src/generate.rs) (fresh ids, exact decimal and
  integer boundaries, choices), [composition](../crates/geo-workloads/src/compose.rs),
  the Q16 [classifier](../crates/geo-workloads/src/classify.rs) and Q14
  [contention](../crates/geo-workloads/src/contention.rs).
- **Importers** ([import/](../crates/geo-workloads/src/import/mod.rs)): OpenAPI 3 (JSON
  or YAML) operations with typed entity slots, a collection POST as producer, schema
  negatives and named security gaps; routes read from Flask/FastAPI/Express/NestJS/
  `http.server` source (fields from handler accessors, DTOs and templates); declared tasks
  and variants typed by tool contracts (fresh request ids, amounts around an approval
  threshold, approved-call workflows with a distinct approver); supplied conversations
  (verbatim and substituted, driven through the stand-in's script mode; each distinct
  argument value is its own variable, so two calls with different values of one
  argument replay as supplied); existing tests.
  Developer inputs (API service and port, fixtures, test principals, completions,
  conversations, the carrier header) live in `.geometer/workloads.toml`, a config
  passed with `--config`, or a declarations directory (`--declarations`) for projects
  Geometer must not modify.
- **Execution** ([workload.rs](../crates/geo-host/src/workload.rs), `geo workload
  import|run`). One environment is provisioned with Postgres gateways; each recipe runs
  from a clean reset. HTTP nodes of a wave leave the driver container together
  (`fetch-batch`); process nodes run in their service with `GEO_ACTION` set; approvals go
  to the double's authority. Completions are awaited within their bound. Reports show
  inputs (credentials as references), outcomes, contention, rule checks and findings.
  Composition modifiers: `@consume`, `@as=<principal>`, `@retry=<node>[:<expect>]`,
  `@with=<input>:<value>`, `@expect=<node>:<outcome>`, `@from=<input>=<k>:<node>:<path>`.
- **Sessions** ([promote.rs](../crates/geo-host/src/promote.rs)). The session shell now
  records every command with its exit status and directory. `geo shell promote` builds a
  recipe on the frozen workspace (edits included) with URL slots and without secrets;
  `geo workload replay` runs it in fresh sandboxes and compares exit statuses. The session
  shell also became interactive again: it was started with stderr redirected, so bash had
  no prompt or history.
- **Fixtures.** The [R5 store](../qualification/applications/r5/store/compose.yaml)
  (Python API with an OpenAPI document and a carrier, Node worker, Postgres, RabbitMQ, TS
  and Python agents) and a [voting-app config](../qualification/applications/r5/voting/workloads.toml)
  for the unmodified enrolled project.

## 8. Controlled exploration core (R6)

Decisions are in [ADR-0008](adr/0008-controlled-exploration-core.md). The core is pure
and tested against finite models; section 13 drives it live through the controlled tool
gateways.

- **Protocol.** An adapter offers a `Decision` (eligible `Alternative`s with footprints,
  actor and optional `enabled_by`); the explorer permits one (`apply`); the adapter
  acknowledges dispatch (`ack` applied) and later settles it (`settle`: terminal phase,
  actual accesses). The [ledger](../crates/geo-search/src/ledger.rs) refuses a second
  permit, a permit for a decision that is not open and an ineligible choice before
  sending, and records adapter nonconformance: settled without a permit, another choice,
  twice or before dispatch; accesses outside the offered footprints; `enabled_by` naming
  what has not run or contradicted by earlier eligibility; re-offered or changed
  alternatives; permits never dispatched or settled. [Eligibility](../crates/geo-search/src/offer.rs)
  rejects malformed offers. The [session guard](../crates/geo-contracts/src/session.rs)
  accepts `settle` only for an offered decision and eligible choice.
- **Dependence** ([dependence.rs](../crates/geo-search/src/dependence.rs)): same actor or
  enabling; no footprints = unknown everywhere; `unknown` scope conflicts within its
  namespace, reads included; opaque predicates conflict with any write there; inclusive
  ranges; unorderable values may overlap; order-sensitive `Monitor`s force dependence.
- **Explorer** ([explore.rs](../crates/geo-search/src/explore.rs)): one trial per verified
  reset (the generation must increase), prefix replay with divergence detection, then
  seeded random, exhaustive, sleep-set or source-set DPOR choices. Source-set DPOR
  degrades to full exploration without actors or `enabled_by`, or when another actor's
  step disables an alternative; an actor offering several alternatives is explored whole
  (R7, section 10). Reductions need conformance `Evidence`.
- **Frontier and reach.** `Explorer::frontier` is a `Frontier` contract record (depth-first
  path with backtrack/done/sleep sets, random-walk visits, dependence digest, last
  generation, reach); `Explorer::resume` continues it with consumption intact. Reach is
  counts: decisions, unexplored and pruned alternatives, exhausted budget, halts and
  notes (depth cuts void reduction soundness). Never a percentage.
- **Conformance** ([conformance.rs](../crates/geo-search/src/conformance.rs)): an exhaustive
  run under the ledger with accesses on every settlement, plus six protocol probes.
- **Reference parity.** [geo-reference](../crates/geo-reference/src/model.rs) gained a
  stepping `Run` (checked against `explore`) and an order-sensitive `Precedes` property.
  A [model adapter](../crates/geo-search/tests/support/mod.rs) drives it through the
  protocol, with deliberate faults and sound footprint widening. The
  [parity test](../crates/geo-search/tests/parity.rs) generates models with spawns,
  branches on contended reads, transactions, effects and monitors: exhaustive search
  reproduces the reference enumeration exactly; both reductions keep every verdict class,
  final state and actual-access trace class (40 cases by default, 600 in the R6 case). With
  exact footprints both explored exactly one complete execution per trace class. Q18 and
  Q19 demonstrations are in [dependence.rs](../crates/geo-search/tests/dependence.rs) and
  [conformance.rs](../crates/geo-search/tests/conformance.rs); resume and reach in
  [frontier.rs](../crates/geo-search/tests/frontier.rs).

Limits (locks in the model, opaque predicates, conformance cost) are in
[Deferred](Deferred.md) D11; fault and timer limits in D14; live limits in D16.

## 9. Deterministic rule pipeline (R8a)

Decisions are in [ADR-0009](adr/0009-deterministic-rule-pipeline.md).

- **Sources** ([propose/](../crates/geo-rules/src/propose/mod.rs), pure): SQL files
  ([sql.rs](../crates/geo-rules/src/propose/sql.rs): CREATE TABLE/TYPE ... ENUM/UNIQUE
  INDEX, common ALTER TABLE forms, INSERT seeds), OpenAPI 3 request bodies bound to the
  table named like their collection ([openapi.rs](../crates/geo-rules/src/propose/openapi.rs)),
  tool-contract [templates](../crates/geo-rules/src/propose/templates.rs) (the R4 at-most-once
  template) and line-level test [assertions](../crates/geo-rules/src/propose/assertions.rs).
  Each proposal carries a `RuleSource` (file, line, analyzer, basis, excerpt, the service
  whose store enforces it).
- **Families.** Four additive state families (`not_null`, `value_domain`, `unique_key`,
  `reference`) share one checker with `numeric_bound`/`row_invariant`
  (`geo_rules::check_state`), used on a trial's final state and on declared seed rows. SQL
  null semantics are kept; UNIQUE is not compiled to `at_most_once` (delete and re-insert
  is legal). CHECK disjunctions `col = v OR core` become `core` unless `col = v` (plus
  `col = NULL` when nullable); anything no family expresses exactly is rejected as
  unsupported, never approximated.
- **Compile.** Proposals are canonicalized (one-sided bounds, numbers in one form, sorted
  sets and key columns), validated against the catalog (tables, columns, types, tool
  contracts, whether an observer can read the store) and merged by meaning digest with
  every source kept. Rejections (`RuleRejection`, eight classes) are counted and listed.
  Each `RuleCandidate` has its bindings per mode and its result on the seed state; a
  violated seed is kept as a candidate finding (Q25).
- **Review and Explore** ([rules.rs](../crates/geo-host/src/rules.rs)). `geo rules propose`
  lists candidates, rejections, declared-rule problems and notes; `geo rules review <id>
  --accept|--enable-ci|--reject` records a `Review` through
  [activation.rs](../crates/geo-rules/src/activation.rs) as an `Activation` keyed by digest.
  `geo explore` runs declared rules plus every candidate not covered by a declared rule and
  not rejected; a candidate gates (fails the command) only when CI-enabled for its exact
  digest. Observer keys and snapshots are read only when a rule needs state; for the R4
  refund agents the rule set and output are unchanged. `geo workload run` keeps declared
  rules and tool templates.
- **Evidence.** [propose tests](../crates/geo-rules/tests/propose.rs) cover each source,
  deduplication, every rejection class, Q23–Q25, Q27 (stated exemptions) and Q67, and
  differentials against [reference constraints](../crates/geo-reference/src/constraints.rs)
  (SQL three-valued CHECK evaluation, NOT NULL/UNIQUE/FK acceptance);
  [host](../crates/geo-host/tests/rules.rs) and [CLI](../apps/cli/tests/rules_cli.rs) tests
  run on the owned fixtures without starting anything. Limits are in [Deferred D12](Deferred.md#d12--deterministic-rule-pipeline-limits).
  Optional model proposals (R8b) feed the same pipeline; see section 15.

## 10. Faults, hostile content, model alternatives and recovery (R7)

Decisions are in [ADR-0011](adr/0011-faults-and-alternatives-as-decisions.md). Like R6
this is pure and tested against finite models. Live, only the lost reply of an effectful
tool call is offered (section 13); the other fault classes and timers are model-only.

- **Contract.** `Alternative.kind` (optional) marks what an alternative selects besides
  order: a `fault` (`FaultClass`: timeout before or after the effect, partial effect,
  duplicate delivery, ack loss, crash/restart; `of` names the ordinary alternative it
  replaces), a `timer` expiry at a virtual deadline, or a `data` value of a slot (a model
  response, a document, a tool output) with its label and `recorded`/`sampled` source.
  `SearchReach.choices` counts them per class. R6 records decode unchanged.
- **Reference model** ([model.rs](../crates/geo-reference/src/model.rs)). The scheduler
  enumerates moves: steps, picks of a recorded choice, injected faults under a per-actor
  and optional shared budget, and timer expiries. New instructions: tool calls with
  provider idempotency keys and fences, receipt lookup, compare-and-set, a broker queue
  (blocking receive; a lost ack or a crash of the holder redelivers), timer arm/cancel on
  a virtual clock (only expiries advance it; the earliest deadline is due) and choices
  whose empty recording blocks. A crash loses locals, the open transaction and held
  messages and restarts the program; durable effects stay. Properties `Exclusive`,
  `EffectRequires` and `HeldBy`. Hand-derived counts in
  [faults.rs](../crates/geo-reference/tests/faults.rs).
- **Search** ([choice.rs](../crates/geo-search/src/choice.rs),
  [explore.rs](../crates/geo-search/src/explore.rs)). Reach counts each class offered at
  distinct decisions and explored in valid trials, so a fault counts only once
  acknowledged (dispatched and settled). The adapter's exclusions (uncontrolled timers,
  faults it cannot inject, unrecorded requests; in `Decision.excluded`, or an `excluded`
  observation when nothing else is left) become notes that survive resume. Recorded and
  sampled values may not share a decision and are labelled as not enumerating an output
  space. The ledger also reports alternatives that newly appear: declaring one
  independent of the step that enabled it without naming it is nonconformance (the dual
  of the R6 disabling check). Source-set DPOR explores an actor's alternatives together;
  an alternative that vanished because its own actor ran is not a disabling.
- **Footprints.** A crash writes everything its actor owns (private state and the queues
  of messages it holds); arms, cancels and expiries write one shared clock key; faults
  under a shared budget write a `faults` key. Conformance checks settlements against them.
- **Parity.** [fault_parity.rs](../crates/geo-search/tests/fault_parity.rs) generates
  models with callers (retries, idempotency, partial calls), receipt lookups, producers
  and consumers, lease holders, expiring approvals, cancelled timers and recorded choices.
  Exhaustive search reproduces the reference move sequences; both reductions keep every
  verdict class, final state and trace class (40 cases by default, 300 in the R7 case,
  where 172 prune with undegraded source-set DPOR). With fault alternatives excluded,
  the same adapter loses exactly the fault-only violations and reports it.
- **Scenarios.** [faults.rs](../crates/geo-search/tests/faults.rs) searches the exit
  cases (lost-ack refund, repeated message, expired approval, stale worker,
  refund/shipment, crash between provider commit and local receipt, partial effect,
  cancelled timer) with handled variants (idempotency, fencing, receipt lookup, a claim)
  whose faults are explored without a violation, and controls that exclude the fault or
  leave the timer uncontrolled: the violation is then out of reach and reported, not
  claimed absent.
- **Rules.** [`logical_receipts`](../crates/geo-rules/src/lib.rs) counts receipts per
  provider effect: a relayed reply next to the ledger entry, a redelivered callback or
  an idempotent replay is one effect; conflicting receipts of one effect are unknown.
  `at_most_once_effect` and the per-call families use it
  ([tests](../crates/geo-rules/tests/faults.rs), with a differential on duplicated
  observations).
- **Hostile content and model alternatives.** [hostile.rs](../crates/geo-search/tests/hostile.rs):
  tickets are input alternatives and recorded model responses data alternatives; the
  oracle is the allowlist and approval rules on receipts, not the text (a quoted
  injection the agent summarises violates nothing). Branch-only tool calls appear only
  after their branch runs; an unrecorded request is reported, never answered live. The
  same rules as a sandbox Guard stop both violating calls before dispatch, while a
  duplicate after a lost reply needs provider coordination.

Limits are in [Deferred D14](Deferred.md#d14--fault-timer-and-model-alternative-limits-before-live-injection).

## 11. Minimization, portable replay and change verification (R9)

Decisions are in [ADR-0012](adr/0012-minimization-replay-and-fix-verification.md). The
core is pure ([geo-replay](../crates/geo-replay/src/lib.rs)) and is tested against finite
reference models; only `geo replay`'s revision check is wired into the host.

- **Witnesses and runners.** A `Witness` is a workload recipe plus forced decisions:
  alternative ids (`<node>/<occurrence>`) in the order they must be permitted, taken as
  soon as offered, later ones held back meanwhile. Ids stay attached to their nodes, so
  removing a node drops its decisions without shifting the others. Execution is behind a
  `Runner` (one verified reset per run) that the host or a finite model implements.
- **Minimization** ([shrink.rs](../crates/geo-replay/src/shrink.rs)). ddmin over
  non-setup nodes, forced decisions and literal/generated inputs (never path parameters
  or identity bindings), then values: literals toward zero or empty, boundary generators
  toward their first pick. Entity and credential slots and declared setup (with its
  inputs) are never touched. The judge accepts a candidate only when the same rule
  digest is violated, no rule that held is now violated, and every kept node keeps its
  observed class and status class. A node newly refused with 401/403 is an
  `authentication` rejection even when the rule is still violated (Q28). Removing
  declared setup or a producer a kept node binds to is refused without running.
  Every candidate becomes a `ShrinkStep`. The result is `one_minimal` only when the last
  round tried every single step with conclusive evidence within the run budget;
  otherwise it is `smallest_known` and says why.
- **Portable replay** ([replay.rs](../crates/geo-replay/src/replay.rs)). A
  `PortableReplay` pins the rule digest, the revision, environment and config, every
  other dependency digest, the workload and seed, the full decision sequence, faults,
  the model pin (tape), the controlled envelope, node outcomes and the criterion.
  Credential values are refused; `cred/` slots are supplied by the worker, and missing
  inputs block the replay (the missing-inputs part of Q63). `classify` treats any
  changed, missing or unreported pin, a changed rule meaning or a different model
  version as `incompatible`, even when the rule is violated again (Q29).
  An unverified reset or a missing input claims nothing. Otherwise the result is exact
  within the envelope, property reproduced, workload repeated or diverged, with the
  first divergence (decision, fault, tape) stated. `geo replay` now reports a
  revision-only R4 recipe on another revision as `incompatible`.
- **Fix verification** ([verify.rs](../crates/geo-replay/src/verify.rs)). A `Regression`
  holds the rule, its exercise requirements (by default every recorded node runs again
  and stays accepted or stays rejected), the neighbourhood trials required and the
  replay. On a new revision the verdict is:
  - `incompatible`: the workload no longer binds, the rule meaning changed, or a
    dependency other than the revision changed;
  - `reproduced`: the rule is violated in the replay or in any neighbourhood trial;
  - `no_longer_reproduced`: every counted run had complete evidence and exercised the
    rule, requirements held, and the required neighbourhood trials ran (at least one
    after a diverged replay);
  - `inconclusive` otherwise (Q30).
- **Model upgrades** ([upgrade.rs](../crates/geo-replay/src/upgrade.rs); the live host flow is
  [section 29](#29-live-model-upgrade-checks-q56)). The
  recorded-output regression (baseline tape) and fresh samples of the candidate version
  are separate experiments with separate claims. Without fresh samples an upgrade is
  `not_evaluated`. Mislabelled runs, the baseline version as candidate, and samples
  beyond the budget are refused. No claim says an upgrade passed (Q56, capability A40).
- **Evidence.** [Tests](../crates/geo-replay/tests) run witnesses on geo-reference models
  through a [runner](../crates/geo-replay/tests/support/mod.rs): one actor per node,
  dependencies as spawns, and per-revision programs for sessions, orders, refunds and
  balances. The tests cover generated shrink cases with an independent re-run and
  one-minimality checks, and a negative control per rejection class. A violation-only
  oracle is shown to accept an authentication error that the judge refuses. They also
  replay from encoded bytes on a fresh worker with 14 pin mutations, check a real fix
  against sabotaged "fixes" and an incomplete fix caught by neighbourhood trials, and
  check upgrade labels. Limits are in [Deferred D15](Deferred.md#d15--replay-minimization-and-fix-verification-before-live-wiring).

## 12. Qualification workflow

[Case manifests](../qualification/cases) define commands, input paths, parsers and
required scenarios. [The runner](../tools/geo-qual/src/run.rs) produces artifacts;
[the checker](../tools/geo-qual/src/check.rs) validates claims against evidence.
Freshness matters: a changed source tree may invalidate a previously passing case.
The system acceptance requirements remain in the
[workspace qualification spec](../../docs/engine/qualification.md).

Run from the repository root:

```sh
cargo run -p geo-qual -- run --gate R1
cargo run -p geo-qual -- check
```

Select the affected gate: contracts/storage/reference changes need R1 evidence;
process/discovery changes need R2; environment/reset changes need R3. New semantics
need new cases, not retroactive reinterpretation of old passes.
[tools/check.sh](../tools/check.sh) combines formatting, lint, component checks,
contract generation/purity, donor-reference checks and gate validation. It does not
replace executing required live cases. Before committing, run
`cargo run -p geo-qual -- prune` as required by [AGENTS.md](../AGENTS.md).

## 13. Live exploration and faults

Decisions are in [ADR-0013](adr/0013-live-exploration-through-controlled-gateways.md).
This wires the R6/R7 cores (sections 8 and 10) to live environments through the HTTP
tool gateways. Other boundaries are observed, not controlled.

- **Controlled gateway** ([control.rs](../adapters/boundaries/gateway/src/control.rs),
  [hgw.rs](../adapters/boundaries/gateway/src/hgw.rs)). With `EnvOptions::controlled`,
  a tool gateway holds every tool call (REST route or MCP `tools/call`) before dispatch
  and offers the held calls as one `Decision` over the existing control channel.
  - **Alternatives:**
    - ids are `<actor>/<tool>.<operation>:<k>`;
    - the actor comes from the host's address map, and an unmapped peer has unknown
      causality;
    - footprints come from the operation's `entity_key` in `tools.toml`, carried as
      `FOOTPRINT` routes, with unknown scope otherwise;
    - an effectful call adds a `+lost-reply` fault (`timeout_after_effect`).
  - **Permits:** each is checked (generation, duplicate command, offered, still held),
    acknowledged `applied`, dispatched once, and settled with observed accesses. Those
    accesses are the declared footprint, downgraded to a read when the provider made no
    effect.
  - **Pass-through and reset:** MCP session messages and model calls pass through. A
    reset releases held calls without dispatch. The one-shot faults of the uncontrolled
    mode are unchanged.
  - **Lookup hook:** the payments double gained a refund lookup by order
    (`GET /v1/refunds?order_id=`).
- **Host plumbing** ([gateway.rs](../crates/geo-env/src/gateway.rs),
  [runtime.rs](../crates/geo-env/src/runtime.rs)). Collectors keep offers, acks and
  settlements and send permits. `Env::spawn` starts an actor without waiting.
  `Env::address` and `Env::map_actor` bind actors to gateways after each reset.
- **Live adapter** ([live.rs](../crates/geo-host/src/live.rs)).
  - `begin` does a verified reset (complete receipt, trial permit) and maps the actors;
    each gateway acknowledges the map. It also reads observer state if rules need it.
  - The first exchange starts the actors. Each exchange forwards a permit to the gateway
    that offered it, relays the acknowledgment, and waits for quiescence: every actor
    held or exited, every permit settled. Then it offers one aggregated decision (ordinary
    first, fewest-permits actor first).
  - A stall, or a hold beyond the limit, becomes a `stalled` observation. The hold limit
    is two thirds of the declared `TOOL_TIMEOUT_MS`, capped at 20 s. geo-search
    ([explore.rs](../crates/geo-search/src/explore.rs)) ends that trial as
    `End::Stalled`, never explored, and halts.
  - `run_forced` runs one trial with forced alternative ids (default policy for the
    rest), checked by the same ledger. `observed` returns `geo_replay::Observed`:
    schedule, checks with rule digests, one `NodeOutcome` per actor, divergence and
    completeness. The interface is documented in the module.
- **`geo explore`** ([explore.rs](../crates/geo-host/src/explore.rs)).
  - A scenario is a declared `[[scenario]]` of tasks, or a task alone.
  - Each is searched by `geo_search::Explorer` over the live adapter. The default is
    bounded exhaustive (depth 8, 24 trials), then seeded random walks if that budget ran
    out. Options: `--strategy --seed --depth --trials --random-trials --scenario`, and
    `ExploreOptions::new`.
  - Sleep sets and source-set DPOR run only after `geo_search::conformance` passed on the
    live adapter in that environment, and the report says why.
  - **Per-scenario report:** reach, unexplored alternatives, exhausted and wall budgets,
    conformance, hold limit and client timeouts, stalled or invalid trials, and the
    operations and actors absent from the first trial but reached by re-execution (Q17).
  - **Findings:** the first violating trial per rule and scenario is the finding, and the
    rest are listed in `also_violated_in`. The permitted schedule is stored beside it
    (`finding-schedules`). `geo replay` forces that schedule with the recorded tape and
    no model upstream. Older findings replay through the one-shot faults.
  - Parity is attributed only from single-actor scenarios.
- **Stdio adapters and the Go probe** ([stdio.rs](../crates/geo-host/src/stdio.rs),
  [go-adapter](../qualification/probes/go-adapter/main.go)).
  - An adapter process speaks framed geo/2 envelopes over stdio. Every host frame is
    answered by envelopes and then an empty frame. `reset` carries the context of the
    trial it begins and takes no sequence number.
  - The Go probe (a0 reads then writes k, a1 writes k) passes conformance with all six
    probes and earns sleep-set evidence
    ([test](../crates/geo-host/tests/go_probe.rs)). Its `-broken=double-dispatch` and
    `-broken=extra-settle` variants are rejected for those reasons.
- **Fixtures.**
  - The R4 agents gain `CHECK_REFUNDS` (look up the order's refunds; if the request is
    already refunded, email the customer instead) and `TOOL_TIMEOUT_MS`. Defaults are
    unchanged.
  - Declarations for the R4 project:
    [r7/refund-lost-ack](../qualification/applications/r7/refund-lost-ack) (lost ack in
    both agents, idempotent variants) and
    [r6/refund-contention](../qualification/applications/r6/refund-contention) (TS and
    Python agents on one request, idempotent control).
  - [r6/refund-desk](../qualification/applications/r6/refund-desk) covers mixed services:
    a Python agent (a copy of the R4 one) and a Node worker draining a Postgres job
    queue.
  - Agents idle under a SIGTERM-aware command with a trivial healthcheck, so a verified
    reset takes seconds.
- **Evidence.**
  - [controlled.rs](../adapters/boundaries/gateway/tests/controlled.rs) runs in process.
  - [live_search.rs](../crates/geo-host/tests/live_search.rs) runs live:
    - lost-ack in both agents with controls;
    - six interleavings of two agents, where four refund twice and the email appears
      only on the other two;
    - agent plus queue worker;
    - live conformance and then sleep sets, which keep the violation;
    - a forced schedule and a stall.
  - The R4 CLI slice passes unchanged on the live explorer.

Limits (HTTP tool calls only, one actor per service, declared rather than
cross-checked accesses, no retry policy for stalls; the other R7 exit cases are live, section 17)
are in [Deferred D16](Deferred.md#d16--live-exploration-limits) and the R6/R7 ledger gaps.

## 14. Desktop, workspace and CI (R10)

Decisions are in [ADR-0014](adr/0014-desktop-workspace-and-ci.md); limits are in
[Deferred D17](Deferred.md#d17--desktop-workspace-and-ci-limits).

- **One application layer** ([app.rs](../crates/geo-host/src/app.rs)). The CLI's
  `geo ci` and `geo app worker`, the workspace server (`geo open`) and the Desktop shell
  all call it. It reuses the host operations (`explore::explore`, `run::run_tests`,
  `workload::run`, `explore::replay`, `rules::*`, `session::*`) and never re-implements
  them. `app::explore_options` is the single place `ExploreOptions` is built.
- **Projects** are grants of a canonical folder. They are re-checked on every use: a
  folder that was removed or replaced by a link elsewhere is refused. Opening only
  reads.
- **Readiness** ([readiness.rs](../crates/geo-host/src/app/readiness.rs)) runs five
  read-only stages (files, services, agents/tools/tasks, rules, workloads). From them it
  builds:
  - a summary sentence;
  - what was found;
  - the automatic plan behind "Check this project":
    - explore declared agent tasks;
    - run the project's tests;
    - otherwise up to eight API workloads;
  - one grouped request for what is missing: tasks for an agent, undeclared endpoints,
    ambiguous choices, human gaps, or "nothing runnable".
- **Checks** ([jobs.rs](../crates/geo-host/src/app/jobs.rs)).
  - The record is written (`queued`) before a detached worker process starts. The worker
    is `geo app worker <id>`, or the Desktop binary with `--geo-worker`, in its own
    process group.
  - The worker writes a plain stage, counters, per-step summaries and a log. The stage
    comes from host log lines ([outcome.rs](../crates/geo-host/src/app/outcome.rs)).
    The campaign id is learned from `campaign-roots` as soon as explore writes it.
    Invalid or diverged live runs count as missing evidence; stalled runs are stated
    limits.
  - Stop sends SIGTERM to the group, then SIGKILL.
  - A dead worker is detected by pid (on the next read). Its check is marked
    `interrupted` or `cancelled`, its campaigns interrupted and its unfinished trials
    invalid, and `session::gc` removes its containers.
  - `geo ci` runs the same check in a thread.
- **Shared home** ([home.rs](../crates/geo-host/src/home.rs)). Every process holds a
  shared lock on `<home>/lock`. Crash recovery (`Store::reconcile`) runs only when an
  exclusive try-lock succeeds, so a CLI command or worker no longer interrupts a live
  process's campaigns ([app tests](../crates/geo-host/tests/app.rs)).
- **Outcomes.** One classification drives both the workspace headline and `geo ci`'s
  exit code (1 confirmed, 3 infrastructure, 2 missing evidence or nothing to check or
  stopped, 0 otherwise). There is no "safe" and no percentage.
- **Problems in plain words** ([story.rs](../crates/geo-host/src/app/story.rs)). A
  problem reads in this order:
  1. The consequence, built from the rule's family, the tool contract's intent key and
     the provider's receipts: "Order o-1 was refunded twice for the same refund request
     rr-1".
  2. Numbered events with actors, from the stored observations. With live search
     (section 13), each held call is attributed to its actor through the finding's
     recorded schedule (`finding-schedules`), and the order is the order Geometer let
     the calls through. The fault is named as Geometer's deliberate simulated failure.
     The model's calls are one context line, because the model gateway is not part of
     the schedule.
  3. Evidence: the rule as expected, the tool's own records as observed, the calls, and
     effects in a table.
  4. Coverage limits in words, from `coverage.scenarios`: per scenario, the runs,
     choice points and lost replies tried, and whether every choice within the depth
     bound was tried. Also: stalled runs, simulated tools, the recorded model, and the
     rules no run exercised.
  5. Replay status.
  6. A local "fix context" text.

  A problem counts as confirmed if its rule was approved when it was found, or if that
  exact digest was later accepted in review. Technical ids and raw details stay in the
  response's `details`.
- **Rules.** Yours, suggested, in use and not relevant, each as one sentence. "Use this
  rule" and "Also check it in CI" are the two review steps (`rules::review`); only
  CI-enabled or declared rules make `geo ci` fail.
- **Check my fix and Keep this check** (wired 29 September 2026; they were seams before).
  - `app::verify_fix` calls `replay::verify(home, finding, None, log)`: the recorded run
    is replayed on the project as it is now, plus a bounded set of nearby cases, and
    `geo_replay::verify` decides. `outcome::fix_summary` puts the verdict in words:
    "Still happens", "Fixed within what was checked" (the explanation says what was
    checked: the recorded run and N nearby cases, not every situation), "Could not
    tell", or "Cannot check on this version". Nothing is called fixed or safe
    unqualified.
  - `app::keep_regression` calls `replay::keep_regression_with` (idempotent) and writes
    the reviewable file under `.geometer/regressions/` (or the external declarations'
    `regressions/`). Both run as background checks (kinds `verify` and `keep`, one step
    each), so they survive restarts like any check. `app::regressions` lists a
    project's kept checks with their last result.
  - A problem whose run cannot be repeated live (a finding from before live search has
    no stored schedule; a scenario no longer in the task list) is detected up front by
    `app::cannot_replay_live` (`replay::load`, which reads records only). The problem's
    `actions` carry the reason in words, the buttons are disabled with that reason, and
    `start_check` refuses with a typed `Unavailable` (HTTP 409) before anything starts.
  - The problem story also carries `fix_check` and `keep_check` (the latest of each for
    that problem) so a reopened page shows the last result or a check still running.
- **CI runs kept checks.** After the automatic plan, `geo ci` runs
  `replay::run_regressions` (what `geo regression run` uses) on the project and folds it
  into the same policy: a reproduced kept check is a confirmed failure (exit 1);
  inconclusive or incompatible is missing evidence (2); a kept check that could not run
  is an infrastructure failure (3); precedence as before (`ci::fold_kept`). The report's
  `kept_checks` lists each check's result and the JUnit output has a `geometer.kept`
  suite with one test case per kept check. Kept checks run only for the automatic plan
  (not with `--kind`). If running them fails for infrastructure reasons the whole kept
  set is reported as one infrastructure failure.
- **Server** ([open.rs](../crates/geo-host/src/open.rs), axum).
  - Binds 127.0.0.1 only and checks `Host` and `Origin`.
  - Authenticates with a one-time sign-in code exchanged for an HttpOnly SameSite=Strict
    cookie, or with the bearer token file for local tools (`/api/sign-in-link` mints
    links for them).
  - Accepts JSON-only writes and sends a strict CSP.
  - Serves the JSON API and the terminal WebSocket (a PTY running `docker attach` into
    the `geo shell` session, [terminal.rs](../crates/geo-host/src/app/terminal.rs)).
  - Serves the web build embedded by [build.rs](../crates/geo-host/build.rs); the web
    build touches `apps/web/dist-trigger.txt` to re-embed.
  - Keeps the early workspace's read-only routes.
  - Authorization is tested in [server tests](../crates/geo-host/tests/server.rs).
- **Web workspace** ([apps/web](../apps/web/src/App.tsx), React + Vite).
  - Sections: Project, Checks, Problems found, Rules, Terminal, History. Guard and Prove
    are listed as not available yet.
  - Each project page has one dominant action.
  - Tokens follow the UX design system (light by default, plus dark). Fonts are bundled
    under the OFL, with notices in `dist/licenses`.
  - 44 px targets, visible focus, text-plus-icon status, reduced motion.
  - [vitest](../apps/web/src/screens.test.tsx) renders screens from responses captured
    from the real host. It checks that no technical term appears outside Details, and
    runs axe.
  - [Playwright](../apps/web/e2e) drives the real `geo open` with real checks.
- **Desktop** ([apps/desktop](../apps/desktop/src/main.rs), Tauri 2).
  - Runs the server in-process and opens the sign-in link. The page has no IPC.
  - The native folder picker is behind `/api/pick-folder`.
  - The executable doubles as the check worker.
  - Closing the window stops the server. Checks and terminals keep running and are
    recoverable.
  - [desktop_smoke.py](../tools/desktop_smoke.py) launches a copy of the built .app and
    checks through its API that the WebView signed in and used the API, and that it
    shares the store with the CLI.
- **`geo ci`** ([ci.rs](../crates/geo-host/src/app/ci.rs)) writes JSON (the problems
  with gating, missing evidence, approved rules not exercised, and the policy) and JUnit
  XML. Confirmed findings are failures, candidates are skipped with a note, and unknown
  approved checks are errors. It reports "0 kept checks" when there are none rather than implying a pass.

Evidence is in [r10.toml](../qualification/cases/r10.toml).

## 15. Recording tool double, domain agents and model proposals

Decisions are in [ADR-0015](adr/0015-recording-double-and-model-proposals.md); limits in
[Deferred D18](Deferred.md#d18--recording-double-domain-agents-and-model-proposals).

- **Recording HTTP double** ([recording.rs](../adapters/boundaries/gateway/src/double/recording.rs)).
  `double = "http"` in `tools.toml` ([tools.rs](../crates/geo-env/src/tools.rs)) declares
  a tool API as operations on templated routes (`{param}` binds one path segment) plus a
  fixtures file (`responses` by concrete `METHOD /path`, seeded `collections`). An
  operation `creates`/`updates`/`deletes` a collection resource (an effect: ledger entry
  with the body fields and path parameters as arguments, integer or prefixed sequence
  ids, declared default fields that may name the new `${id}`) or `lists`/`gets` resources
  (reads that see this trial's effects). Undeclared requests get their fixture or a 404
  naming the missing route; every request is logged with request/response digests
  (`/__geo/requests`, `Env::tool_requests`). Declared idempotency keys replay the first
  response (`Idempotent-Replayed`) or refuse reuse with a different request (422).
  Operations with an `mcp` name are MCP tools on the declared MCP path. The spec travels
  as the binding's seed (`double:spec`, so it is in the environment digest) and reaches
  the container in `GEO_DOUBLE_SPEC`; the ledger/digest/state/reset/approvals API is the
  payments double's, so receipts, reset verification and the Guard are unchanged. The
  HTTP gateway resolves operations with the double's matcher (most specific route wins),
  so the gateway's operation names equal the ledger's. Tests:
  [gateway](../adapters/boundaries/gateway/tests/recording.rs) (including a lost reply on
  a templated route), [declarations](../crates/geo-env/tests/recording_tools.rs).
- **Domain agents.** Enrolled in [agents.toml](../qualification/corpus/agents.toml) and
  pointed at the tool world only through documented plain-HTTP base-URL settings:
  - [ChatGPT-CodeReview](../qualification/applications/agents/agent-ts-chatgpt-codereview)
    (TS GitHub Action on Probot): `GHE_HOST`/`GHE_PROTOCOL=http`, `OPENAI_API_ENDPOINT`;
    built from source with its own build script; webhook deliveries by a small driver.
    Reviews are state: its `synchronize` path lists its own earlier review and compares
    commits, so a redelivered synchronize is deduped by the agent itself; a redelivered
    `opened` event is reviewed twice (violates the declared one-review-per-commit rule).
  - [pr-agent](../qualification/applications/agents/agent-py-pr-agent) (Python CLI):
    `GITHUB.BASE_URL`, `OPENAI.API_BASE` (Dynaconf environment); `/ask` posts one answer
    comment per question (two questions: a valid repeat; the same question twice: a
    violation of the one-answer-per-question rule). Its base URL is a URL, so discovery
    attributes GitHub to it.
  - Failed onboardings (static, reason recorded): villesau/ai-codereviewer (Octokit
    without base URL), cirolini/genai-code-review (PyGithub without base URL), the Stripe
    toolkit (constant https MCP URL). The corpus driver
    ([agent_corpus_run.py](../tools/agent_corpus_run.py)) holds per-entry expectations.
  The model is the scripted stand-in, so the agents post its fixed text: what is exercised
  is their own effect paths against the double's state.
  On the live searched explorer (section 13) the agents' reads matter: a call to a route
  the tool file does not declare is treated as an effect, so a lost reply was offered on
  every fixture read (pr-agent makes about thirty reads per question) and the depth bound
  cut baselines before the answer. Both tool files now declare their fixture routes as
  reads (the double serves a declared read with no collection from the fixtures), and the
  corpus driver explores with depth 96. The driver's expectations: every task has one
  fault-free trial that ended complete with the ledger's effects; a defective control is
  found in a fault-free trial; no valid repeat is found fault-free; explored trials
  exclude stalled ones. Findings that need a lost reply are recorded separately: on
  ChatGPT-CodeReview a lost reply on `create_review` makes the Action post a second review
  (also for `review-opened` and the redelivered `synchronize`), a lost-ack duplicate found
  by search, bounded to the trials run (two of four scenarios finished within 24 trials).
  pr-agent's lost replies produced no duplicate.
- **Model proposals (R8b).** [geo-models](../adapters/models/src/lib.rs) is the provider
  boundary: a scripted stand-in and local Ollama over plain HTTP on loopback (R18 added
  OpenAI-compatible HTTPS backends with consent, keys and prices: [section 30](#30-model-providers-keys-and-consent-r18);
  the Ollama backend itself is unchanged). It refuses `:cloud`/`-cloud` names, models Ollama lists with a remote host or
  without local weights (fail closed if the metadata cannot be read), and non-loopback
  endpoints without `--allow-remote-endpoint`; budgets bound estimated prompt tokens
  (before the call), output tokens (`num_predict`), wall time and cost (0 for local); the
  call uses `think:false`, JSON format, a seed and `keep_alive:0`. Failures are outcomes
  (`unavailable`, `refused`, `over_budget`). The prompt and parser are pure
  ([model.rs](../crates/geo-rules/src/propose/model.rs)): the catalog with service-prefixed
  table names, the candidates deterministic sources already found, and numbered excerpts
  (tests, docs, code, API, schema; bounded by the prompt budget, most relevant first).
  Proposals must use listed names and cite shown lines; they go through the same
  `compile()` as other sources, so a valid one is a `candidate_rule` with basis
  `model_proposal` and the rest are counted rejections (unknown name, type mismatch,
  unsupported family, `unbound` when uncited) or an unreadable answer.
  [rules.rs](../crates/geo-host/src/rules.rs) persists each `geo rules propose --model`
  call by request digest (backend, model, endpoint, seed, budget, excerpts, request and
  response digests, usage, outcome, answer); `geo rules propose`, `geo rules review` and
  Explore replay the stored answer and never call a model, and report it stale when the
  sources changed. Tests: [boundary](../adapters/models/tests/models.rs),
  [parser](../crates/geo-rules/tests/model.rs), [host](../crates/geo-host/tests/model_rules.rs),
  [CLI](../apps/cli/tests/rules_model_cli.rs).
- **Controls and measurement.** Must-not-flag controls ported from the engine corpus are
  [controls.rs](../crates/geo-rules/tests/controls.rs). [r8b_measure.py](../tools/r8b_measure.py)
  compares model-only candidates with the R8a baseline on six ported, scrubbed,
  implementer-labelled fixtures ([r8b](../qualification/applications/r8b/README.md)):
  precision (strict and counting plausible labels), incremental yield, invalid rate,
  tokens, time and cost per seed; the latest numbers are in the R8 ledger gaps.

## 16. Live minimization, replay and fix verification

Decisions are in [ADR-0016](adr/0016-live-minimization-replay-and-fix-verification.md).
This runs the R9 core (section 11) over the live world of section 13, in
[replay.rs](../crates/geo-host/src/replay.rs). The module's docs give the JSON shapes
Desktop receives.

- **Runners.**
  - A live scenario becomes a workload recipe with one process node per task:
    op `<service>:<run template>`, with the input an identity slot holding the
    declared input text verbatim.
  - `LiveRunner` implements `geo_replay::Runner` through `live::run_forced`: one
    verified reset per run, forced ids permitted as offered, and the scenario's fault
    setting respected.
  - `WorkloadRunner` runs R5 recipes through `workload::run_recipe` in wave order. It
    has no schedule control, so a forced id is a divergence.
- **Shrinking** (`geo shrink <finding>`).
  - `geo_replay::shrink` runs with `Config::confirm` = 2: the original and every
    executed candidate run twice, and the verdicts must agree. A disagreement is a
    `flaky:` refusal counted as unknown. After shrinking, the host replays the
    accepted witness twice more from fresh resets.
  - A refused replay leaves the result unaccepted (reported as flaky), and the
    finding keeps its original witness.
  - The ShrinkReport artifact and a JSON summary are kept with the finding
    (`finding-shrinks`).
  - `one_minimal` is claimed only when the core established it with confirmed runs,
    with the basis stated. Otherwise the result is the smallest known.
  - Live, the tasks (nodes) and forced decisions shrink. Task inputs are identities
    and are never simplified.
- **Portable replay.** A PortableReplay records these pins:
  - the revision, as the snapshot digest without `.geometer/regressions/`;
  - the environment plan, a path-independent projection of services, builds,
    commands, environment and secret references;
  - the scenario and its fault setting;
  - the dependency map: external declarations, each tool and model binding, pulled
    image ids (resolver, backing services, Dockerfile bases), the gateway binary
    digest and Geometer's `Cargo.lock` and `toolchains.lock`;
  - the model pin: the stand-in, the gateway build and the tape digest;
  - the full decisions, the faults derived from them, and the node outcomes.
  It is recorded from the shrink's confirming run, or, when nothing was shrunk, from
  the finding's own schedule run twice.
- **Clean worker** (`geo replay <finding> --clean-worker`).
  - `export_bundle` writes the record, the tape, a copy of the project's snapshot
    files and a copy of external declarations.
  - `worker_replay` uses only that bundle: a fresh home (store, vault, pull ledger),
    fresh containers built from the copy, rules re-derived and the target found by
    digest, the recorded tape and no model upstream. The report says the Docker
    daemon and build cache are shared with the original host.
  - `geo_replay::replay::classify` gives exact, property, repeated, diverged or
    incompatible. Any changed pin is incompatible.
  - The endpoint policy (deny by default, tool and model hosts routed to doubles) is
    part of the report.
- **Fix verification** (`geo verify <finding> [--path <checkout>]`).
  - The host provisions the changed checkout and validates that every node's service
    still exists.
  - It re-derives the rules; a missing digest is incompatible. It then replays the
    decisions with the scripted stand-in (same version).
  - It searches the neighbourhood with `geo_search::Explorer::seeded`: an exhaustive
    depth-first search seeded with the replayed path, nearest neighbours first,
    running as many trials as the regression requires plus two.
  - `geo_replay::verify` decides the verdict. Both checkouts and the verdict are
    stored (`fix-verifications`).
- **Regressions** (`geo regression keep|list|run`).
  - A kept Regression is content-addressed: its id derives from its digest, and
    keeping it again is idempotent.
  - It lives in the store and as a reviewable JSON file under `.geometer/regressions/`
    (or `regressions/` beside external declarations). The file carries the canonical
    record, its digest (checked on load) and the tape.
  - Both places are outside the revision and declarations pins.
  - The required neighbourhood is the number of alternatives the recorded witness
    left untaken, capped at 4. `--allow <node>=<outcome>` records an explicit allowed
    outcome (a 409 on a duplicate retry), and `verify::allow` refuses `unknown`.
  - `run` verifies every kept regression on the current checkout.
- **R8 live.**
  - `geo workload run` now adds the state candidates (rules that read a store) to the
    declared rules and tool templates.
  - It reads observer snapshots before and after each recipe, as Explore does, and
    reports `observer_state`.
  - Candidate findings keep the `candidate_rule` intent and never fail the command.
    A meaning CI-enabled in review runs as `approved_rule` and does.
  - The fixture [r8/desk-state](../qualification/applications/r8/desk-state) is the
    refund desk plus a test file whose status membership assertion becomes an
    unenforced value-domain candidate.
- **Evidence.**
  - [live_replay.rs](../crates/geo-host/tests/live_replay.rs), lost-ack case, runs:
    - shrinking from 2 to 1 forced decision, confirmed;
    - an exact replay on a clean worker;
    - an incompatible replay after a tool-contract change;
    - keep;
    - verification of the unchanged checkout (reproduced),
      [refund-agent-no-refund](../qualification/applications/r9/refund-agent-no-refund)
      (inconclusive) and
      [refund-agent-fixed](../qualification/applications/r9/refund-agent-fixed)
      (no longer reproduced, through `geo regression run`, with two neighbours).
  - The same file's contention case shrinks the R6 finding's forced decisions, keeping
    both agents.
  - [live_state.rs](../crates/geo-host/tests/live_state.rs) covers R8.
  - Unit tests check that a clean copy pins the same revision and environment,
    commands are rebuilt verbatim, and the pure flake, allow and seeded-search
    behaviours hold.

Limits are in [Deferred D19](Deferred.md#d19--live-replay-minimization-and-fix-verification-limits):
- no second machine;
- the fresh-model experiment is a separate flow ([section 29](#29-live-model-upgrade-checks-q56));
- actors, inputs and faults are not shrunk live;
- workload findings are not stored.

## 17. Live faults and timers (R7 exit)

Decisions are in [ADR-0017](adr/0017-live-faults-timers-and-exit-scenarios.md); limits are in
[Deferred D20](Deferred.md#d20--live-fault-and-timer-limits-r7-exit). The four R7 exit
scenarios that were only finite models (repeated message, expired approval, stale worker,
refund/shipment; [faults.rs](../crates/geo-search/tests/faults.rs)) now run live through the
controlled gateways of section 13. Fixtures are under
[r7](../qualification/applications/r7) (each has Python and Node workers, its own
`.geometer/` declarations and rules) and the tests are
[live_r7.rs](../crates/geo-host/tests/live_r7.rs), one ignored test per scenario.

- **Recording double additions** ([recording.rs](../adapters/boundaries/gateway/src/double/recording.rs),
  in-process tests in [r7_double.rs](../adapters/boundaries/gateway/tests/r7_double.rs)).
  - **Claims.** `requires`/`requires_absent` on an update: a compare-and-set the double
    enforces (409, no effect, no sequence number).
  - **Virtual clock and expiry.**
    - A `now` that only the host moves; `seed_expiry` arms seeded resources at reset, `expires`
      arms the resource an effect creates or updates.
    - `GET /__geo/timers` and `POST /__geo/expire` are the whole control surface. Timers and
      the clock are in the digest only when a double has any.
  - **Readings.** `guards` record, in the effect's ledger entry, whether the cited approval
    or lease was valid or held and the clock reading; `enforce_if` names the request argument
    that makes a failing guard refuse the call (409, no effect).
  - **Declaration.** All of it is declared in `tools.toml`
    ([tools.rs](../crates/geo-env/src/tools.rs)), which carries it in the double's spec.
- **Timers as alternatives** ([live.rs](../crates/geo-host/src/live.rs)). At quiescence the
  adapter reads the armed timers of every recording double that has any (`Env::timer_tools`,
  `tool_timers`, `tool_expire`) and offers the earliest per tool as `timer:<tool>.<collection>.<id>:<k>`.
  - The alternatives have kind `timer`, boundary timer, the tool's namespace as footprint
    with unknown scope, and unknown causality.
  - Permitting one expires the resource in the double, acknowledges and settles at once. No
    control-channel change.
  - They are offered only while a call is held. With `timers = false` in a scenario they are
    listed in `Decision.excluded` as `uncontrolled: timer <tool>/<key>`.
  - The trace and finding label them (`timer expired: ..`), and they are never a `FaultChoice`.
- **Rules** ([geo-rules](../crates/geo-rules/src/lib.rs)). `exclusive_effects` and
  `effect_requires_reading`, with `EffectReceipt.readings`, all additive in the contract (vectors
  in Rust, TypeScript and Python). They read the provider's own ledger, so the effects are
  proven, not inferred. The workspace shows them as sentences.

What each scenario shows, live. Counts are what the tests assert; every trial starts from a
verified reset and is complete.

| Scenario | Violating variant | Handled variant | Control |
| --- | --- | --- | --- |
| Refund/shipment (`race`, Python refund worker + Node shipment worker) | 6 interleavings; in 4 both workers look before either acts, and the provider's ledger holds a refund and a shipment for one order (proven). One finding of the exclusive-effects rule, 3 more trials listed with it. | `race-claim`: each worker claims the order first; the loser's claim is refused (409, no effect); 4 interleavings, exactly one refund or shipment in each, no finding. | Faults excluded in both; live crashes are not offered (D20), so the claim is not tested under crashes as the model does. |
| Repeated message (`repeat`, `repeat-b`: producer Python + consumer Node, and the reverse) | 21 schedules with the lost replies of every publish and shipment; the lost acknowledgment makes the producer republish, and in 8 the consumer drains both copies and ships twice (2 committed proven shipments of one intent). One finding whose forced schedule holds the lost reply. | `-idem`: the consumer sends the message id as the shipping provider's Idempotency-Key; the same 21 schedules and 8 double deliveries, one effect each, no finding. | `repeat-nofault`: with faults excluded there are 2 schedules, one publish, at most one shipment, no finding, and the fault is reported as excluded. |
| Expired approval (`approval-py`, `approval-ts`) | 3 schedules: the approval's expiry permitted before the read, between the read and the payout, or never. Between them, the unfenced provider accepts the payout and its ledger reads `approval_valid: false` at virtual clock 300 (proven); one finding, schedule with the timer. | `-fenced`: the payout carries the fence, the provider refuses it (409, no effect); no finding. | `approval-py-wallclock`: the timer is not controlled; 1 schedule, no finding, the timer listed as excluded (`uncontrolled: timer payouts/approvals/ap-1`). |
| Stale worker (`lease`, Python token 1 + Node token 2) | 26 schedules with the lease's expiry offered whenever a call is held; 20 contain a write by a worker that no longer holds the lease (`holds_lease: false`), among them: first acquires, lease expires, second acquires and writes, first writes stale. One finding. | `lease-fenced`: the token is checked at dispatch; stale writes are refused (409); no finding. | `lease-wallclock`: uncontrolled; 4 schedules, no finding, the timer listed as excluded. |

Every finding replays from a clean reset with its forced schedule (timer and lost-reply
alternatives included) and reproduces the property; the tests replay one finding per
violating variant. The runs took about a minute for refund/shipment and ten minutes for the
other three tests together on an Apple-silicon Docker VM (about 140 trials).

Limits (crashes, lost requests before the effect, partial effects, consumer-side redelivery,
per-double virtual clocks, wall-clock timers inside services, one fault and one timer class,
bounded exhaustive search only) are in D20 and the R7 ledger gaps. The finite models remain
the check for the classes that are not live.

## 18. Zero-configuration onboarding

Decisions are in [ADR-0018](adr/0018-zero-configuration-onboarding.md); limits are in
[Deferred D21](Deferred.md#d21--zero-configuration-onboarding-limits). The owner's requirement is
that the whole system is automatic: `geo explore <repo>` and the workspace's "open a project" work on an
agent or service repository with no `.geometer/` declarations, and whatever cannot be established
becomes one grouped question with a recommended default. Until now every agent needed a
hand-written `tools.toml`, `tasks.toml` and often `rules.toml`, and a Compose model when the
project had none.

- **Where it lives.** The static part is a new crate,
  [geo-infer](../adapters/discovery/infer/src/lib.rs) (files only: it executes nothing and never
  starts an MCP server on the host). The host side is [infer.rs](../crates/geo-host/src/infer.rs);
  the readiness screen ([readiness.rs](../crates/geo-host/src/app/readiness.rs)) and the web
  onboarding screen ([ProjectPage.tsx](../apps/web/src/screens/ProjectPage.tsx)) present it.
- **Output is the files a person would have written**, in the same formats, so plan, Explore,
  replay, workloads and digest pinning are unchanged. The host writes them, once and
  deterministically, to a generated declarations directory in the home
  (`<home>/onboarding/<project>/declarations/<key>/`), keyed by the project revision, the
  declarations, the answers and the observed traffic. The project is never written (writing changes
  the revision and stales evidence). `geo explore --save-declarations <dir>` and `geo onboard
  --save-declarations <dir>` export them for review and refuse to overwrite a file.
- **Declared wins, with a merge report.** Complete declarations bypass inference entirely (no
  generated directory: the declared files are used byte for byte). Partial declarations are kept
  verbatim and inferred blocks are appended for what they do not cover (per tool host, per agent
  service). The report lists what was declared, inferred, in agreement, in conflict (declared kept),
  declared-only and inferred-only, by comparing the declarations with what inference alone says
  about the same hosts.

### What is inferred

| Fact | Sources, in order of authority | Confidence |
| --- | --- | --- |
| Outside services (tool and model endpoints) | URL-valued settings of the planned services, host-only settings joined to their protocol (`GHE_HOST`+`GHE_PROTOCOL`), URL literals in files baked into the image (Dockerfile heredocs), settings the code reads (`os.getenv`, `.env.example`) for a project with no Compose file | certain (a setting) |
| Operations of a tool | an OpenAPI/Swagger description in the repository whose `servers` name the host; a pinned provider description ([github.json](../adapters/discovery/infer/descriptions/github.json), vendored by [vendor_api_descriptions.py](../tools/vendor_api_descriptions.py) with commit, SHA-256, license and trimming rules); calls in source (`env["PAYMENTS_URL"] + "/v1/refunds"`, method from the nearest client call); MCP tool manifests and annotations; **observed traffic** | certain (description, observed), likely (provider, source), assumed (method inferred from a nearby call) |
| Effect class | HTTP method semantics; MCP `readOnlyHint`/`destructiveHint`/`idempotentHint`; a write verb in an unannotated MCP tool's name (assumed). A query-looking POST, an unannotated MCP tool that is not clearly a write: `unknown` (treated as an effect, no rule, reported) | likely / certain (annotation) / assumed |
| Entity key (footprint) | the path parameters all parameterised operations of the tool share, else the identifier-like argument most operations carry; otherwise *keyless* (access declared, scope unknown) | likely |
| Intent key (same request) | path parameters, required body fields of a description, body fields every observed call carried; unsupported when nothing names an argument, for a provider call the agent has not been seen to make, for an idempotent MCP tool | likely / assumed |
| Idempotency header | only a description that declares one, or a header the code sends | certain / likely |
| Double's routes and fixtures | a POST to a collection creates a resource listed and fetched back by the same collection's GETs; other reads answer the description's own example (URLs rewritten to the tool world); other effects are recorded in the double's ledger | likely |
| Agent tasks | your answer, `action.yml`, README usage examples, driver scripts in the image, package/pyproject scripts, entry files (`json.loads(sys.argv[1])`, argparse, click, commander) | likely / assumed |
| Environment | a Dockerfile becomes the agent service with its endpoint settings pointed at the tool world and test credentials; a node Action with a committed bundle gets a generated Node image, the GitHub context and its `INPUT_*` inputs | likely |

Every fact records its source, where in the project (or which description and commit) it rests on,
and its confidence; the workspace shows them in plain words ("Your agent calls payments.example.
Geometer will answer for it with a simulated service that knows 2 of its calls...").

### Observed traffic: one baseline trial

Source only says which routes the code mentions. When inference has tools with no observed traffic
and a runnable task, `geo explore` first runs that task once with the tool world answering, reads each
recording double's request log and refines the contracts ([infer.rs](../crates/geo-host/src/infer.rs),
`observe_trial`). The trial runs in the sandbox tool world only. The recording double's request log
([recording.rs](../adapters/boundaries/gateway/src/double/recording.rs)) keeps the *names* of body keys, query
parameters and idempotency-like headers of every request, matched or not (never values), and every
`tools/call` to an MCP tool no operation declares. The scripted stand-in
([model.rs](../adapters/boundaries/gateway/src/model.rs)) *tours* the tools an agent offers when it gets a task it
does not know (one call per tool, arguments from its parameter schema), so a baseline trial exercises every tool the
agent has without a task written for the stand-in. The result is stored per project revision and per static inference.

### Tasks and candidates

For every agent service the first runnable task is paired with a variant that runs **the same request
twice** (a retry, a redelivered webhook, a re-run job): whether that duplicates an effect is for the
at-most-once candidate to say, and the lost-reply search already offers a retry after a dropped
reply. Inference writes no `rules.toml`: the existing contract template turns every effect
operation with an intent key into an at-most-once **candidate**, which runs in Explore, is labelled a
candidate and never gates CI or policy until a person reviews its exact digest (Q67).

### The one question, and interventions

What cannot be established is one grouped question, each item with a recommended default (the
start command of an agent, an MCP server's tools, a choice between ways to run a module). It is
shown by readiness, the workspace (a suggested answer to accept or change,
`POST /api/projects/{id}/answers`), `geo onboard` and `geo explore` (which stops before any
environment starts when there is no runnable task and a question is open). Answers are stored in the
home (`--answer id=text`), become facts with source "you answered", and questions shown and answers given are
counted per project for R12.

### Surfaces

`geo onboard [path] [--json] [--declarations dir] [--answer id=text] [--save-declarations dir]` prints
what was worked out and the question; `geo explore` takes `--answer` and `--save-declarations` and prints
the inferred facts; `geo ci`, the workspace and the rules view use the same effective declarations. The
explore report carries `onboarding` (facts, merge report, question, interventions); readiness carries
`auto`, `notes` and at most one grouped `needs` entry with items.

### Parity with declared runs (development targets, 29 September 2026)

Measured by `onboarding_parity.py` (retired, ADR-0057) (case `R12-onboarding-parity`) on
de-declared copies made in a scratch directory (originals unmodified, checked by tree digest;
ticket-booking-system read in place, `git status` clean). The declared side is the committed
evidence and test assertions (`live_search.rs` lost-ack, `R4-agent-corpus-domain-explore` run
20260928T122434.852Z), not a re-run. Every inferred finding is a candidate (`candidate_rule`): none is
confirmed.

| Target | Questions | Baselines | Declared finding | Inferred | Notes |
| --- | --- | --- | --- | --- | --- |
| r4 refund agents (py, ts) | 0 | 4/4 complete | lost-reply then retry refunds twice | **found** for both agents, with the lost reply | extras: the same request run twice refunds twice (agrees with the declared rule); `mail.send_email` twice, which contradicts the declared "no identity" and is counted as a false candidate finding |
| r7 lost-ack fixture | 0 | 4/4 | as r4 | found, as r4 | the `-idem` handled variants are not inferred (business knowledge) |
| r6 refund desk | 0 | 2/2 | a check-then-act race between the chat agent and a queue worker | **missed** | the worker is not an agent and nothing says both channels carry the same refund request; single-actor findings only |
| pr-agent | 0 | 2/2 | repeated question posts twice | **found** (the twice variant, no fault) | its task comes from the qualification-written driver in the Dockerfile |
| ChatGPT-CodeReview | 0 | 3/3 | redelivered `opened` reviews twice | **found**, with and without a lost reply | needed an Actions event made coherent with the fixtures, `GITHUB_RUN_ID` and a `GHE_HOST` endpoint |
| tiny-agents (py, ts) | 1: which tools the MCP server offers (answered) | 2/2 | no finding expected | none of the declared kind; duplicates of the same request found on the answered tools | the tools are unknowable without the answer |
| pr-summary (new, pinned) | 0 | 2/2 but no tool reached | no declared run | none | the action refuses an http model URL ("must use HTTPS"); the baseline run's output is kept in the report and says so (TLS gap) |
| stripe toolkit, ai-codereviewer, genai-code-review | 1 (start command) / 0 / 0 | not run | failed onboardings | reported: https constants and library defaults named as unresolved | static only, as declared |
| ticket-booking-system | 0 | tests and API workloads, no agent tasks | none | none | already zero-config: readiness finds its tests, Postgres and 95 suggested rules; `geo explore` says it has no agent |

Setup interventions per target are the questions above, plus the pre-existing setup the corpus copies
keep (Compose files, Dockerfiles, drivers, the fixture file they delete) that inference did not
remove. Misses become gaps ([Deferred D21](Deferred.md#d21--zero-configuration-onboarding-limits)).
Two things the runs taught: an agent that reads a lot needs its depth budget sized from the baseline
trial (each held call is a permit), and a POST-only guess of intent is not enough to be right about
what a legitimate repeat is; the report keeps that as candidate findings for a person to judge.

### Agent frameworks with no Dockerfile (1 October 2026)

**What the held-out run showed.** On the two held-out agents (the Mastra refund template, the OpenAI Agents SDK customer-service
demo; Explanation section 23) onboarding printed nothing at all: zero facts, zero services, no question. It was not a missing
task heuristic. Neither repository has a Dockerfile, a Compose file or a GitHub Action, so no agent service existed for endpoint
discovery, the model setting or task inference to run on; and both are started as servers (`mastra dev`, `uvicorn`), which are
not tasks. Beyond that, even with an environment by hand (a spike under the Docker mutex) three things stopped a run: the
stand-in answered only `/v1/chat/completions` while both frameworks call `/v1/responses` (404), a Mastra agent needs the `Mastra`
instance for its storage (`Memory requires a storage provider`), and the stand-in's tour of the offered tools built a string for
a tool argument written as a nullable object, so every Mastra tool call failed validation.

**What changed (general, not per repository).**
- [frameworks.rs](../adapters/discovery/infer/src/frameworks.rs) reads agent frameworks from the manifest and the source (files
  only): the OpenAI Agents SDK (`openai-agents` in `requirements.txt`/`pyproject.toml`, `Agent[Ctx](name, model, tools, handoffs)`,
  `@function_tool` with `name_override`/`description_override` or a docstring, handoffs wired after the definitions with
  `a.handoffs = [...]`, `.extend`, `.append`, `handoff(agent=...)`) and Mastra (`@mastra/core` in `package.json`, the exported
  `new Mastra({ agents })` instance whose keys `getAgent` takes, `new Agent({ model, tools, agents })`, `createTool({ id,
  description })`, workflows). The entry agent is the one that routes (named for it, hands to others, never a strict subordinate).
  The scan is textual and string-aware (a parenthesis in an instruction string does not unbalance it).
- Only when the project has no Dockerfile, no Compose file and no node Action, `virtual_service` gives it a service built from a
  generated `framework.Dockerfile`: a Python or Node base (version from `.python-version`, `engines.node` or `.nvmrc`), only the
  manifest's directory (`python-backend/`), the manifest's own install (`pip install -r requirements.txt`; `npm ci` without the UI
  workspaces and with `tsx`, or pnpm/yarn by lock file), `OPENAI_BASE_URL` pointed at `model.example` (read by the OpenAI client, the AI SDK
  and Mastra's model router), a test key, and the project's own non-secret `.env.example` values (`APP_MODE=local`). The model is
  then found by the existing endpoint discovery, so the stand-in is declared the usual way.
- A driver baked into the image (a heredoc, so it shows in the Dockerfile) imports the project's own agent definition and runs the
  entry agent once, the way each framework documents running an agent without its server: `Runner.run(entry, prompt, context=...)`
  (a context object built from the `Agent[Ctx]` class, else its annotated fields) and `mastra.getAgent(key).generate(prompt)`.
  Input guardrails are cleared in the driver's process, because a guardrail asks a model to judge and the stand-in's synthetic
  verdict is not a judgement (stated in the report; the project's files are not changed).
- Tasks use the existing records: source `framework_driver`, confidence `likely` when the prompt is a user message quoted in the
  README (`User: "Can I change my seat?"`, `ask: "I bought API Credits ... Can I get a refund?"`; an `Agent: "..."` answer line is
  not a prompt), `assumed` when it is an input of the project's own evaluation cases (`evals/**/*.json`, `cases[].input`) or the
  tool tour. One task per prompt (at most two), plus the usual same-request-twice variant. New fact kinds `agent` and `agent_tool`
  list every agent (model, tools, handoffs) and tool with its file; the readiness and onboarding text says in plain words that no
  Dockerfile was found and the agent is run once instead of starting its server. A task input with an apostrophe (a prompt) was
  written as an invalid TOML literal and silently dropped every task; it is now a basic string.
- The stand-in ([model.rs](../adapters/boundaries/gateway/src/model.rs)) answers `POST /v1/responses`: a Responses request is
  translated to the chat request it already answers (instructions and developer messages, `function_call`/`function_call_output`
  items, flat function tools, `text.format` JSON schemas), and the answer is returned in Responses shape, whole or as the documented
  event stream; the gateway's model summary reads `function_call` items. The tool tour follows `anyOf`/`oneOf`, nullable type arrays,
  `allOf` and local `$ref`s so arguments of strict schemas are objects.

**Before and after (onboard, no flags).** Mastra refund template: before 0 facts, 0 tasks; after 19 facts, the model, the entry agent
`supportSupervisorAgent` of four registered agents with its four tools and delegation to `triageAgent` and `responseAgent`, seven tool
definitions, three workflows noted, tasks `agent-run` (README question, likely), `agent-run-twice`, `agent-alt` (README's second
prompt), no question. OpenAI customer-service demo: before 0, after 25 facts, 8 agents (the two guardrail agents are listed too),
11 `@function_tool`s, entry `Triage Agent`, the same three tasks from the README's demo flows, no question. Live (`geo explore`, default
arm budget of qualification/r12/budgets.toml, both ran in under 45 seconds): every trial complete, agent exit 0, the model double saw
the tour of tool and handoff calls then the final answer (2 model calls per run), 0 effects, 0 findings.

**What still blocks anything beyond a complete run.** The tools of both agents are functions inside the agent's process acting on
local SQLite (Mastra) or in-memory demo data (the demo): nothing crosses the tool boundary Geometer controls, so no operation,
effect or at-most-once candidate exists to explore and `first useful task` (an effect at a tool) stays empty. Geometer observes
these agents at the model boundary only, which is the gap to close next (see [D21](Deferred.md#d21--zero-configuration-onboarding-limits)).
*Since 17 October 2026 the tools themselves are observed and controlled through the frameworks' hooks; their effects
stay unconfirmed unless they reach a service the tool world answers ([section 42](#42-in-process-tools-of-framework-agents-17-october-2026)).*
*Since 27 October 2026 every command finds these agents the same way (real-agents slice 2): `geo inspect` and `geo env plan --agents`
print the framework line from the same read-only detection as `geo onboard` and `geo check`; a `requirements*.txt` up to two folders
down that holds Python source (not tests, docs or examples) makes a module, with the README's run line as its launch target; and two
lock files no longer stop anything: `packageManager`, the folder's scripts, the README install line, then a lock file newer by more
than a day settle it (a fresh checkout gives all files one time, so equal times settle nothing and the one plain question remains).
A choice in a part that is not the agent's never blocks. The JSON of both commands is unchanged.*
Also: the model the stand-in plays is OpenAI-shaped (an `anthropic/...` model in Mastra would not be answered; it is reported as a
fact); the stand-in's boolean fill is `false`, so guardrails are cleared rather than answered; the context object of an SDK agent is
duck-typed from annotations (an agent that needs real context values fails with its own error, kept visible); installing the
dependencies needs the network at image build, as for any generated environment; a Mastra workflow with human approval is not run (a
task runs the entry agent).

## 19. Release and operations (R13)

Decisions are in [ADR-0019](adr/0019-release-operations-and-recovery.md); limits are in
[Deferred D22](Deferred.md#d22--release-and-operations-limits). The only claimed platform is
**macOS arm64 with Docker Desktop**; candidates are **unsigned** (the .app carries only
the ad-hoc signature Apple silicon needs). Everything below installs into a scratch
prefix in tests; nothing touches `/Applications`, system paths or the keychain.

- **A candidate** ([tools/release](../tools/release)).
  - `build.sh --candidate NAME --out DIR [--desktop]` compiles the candidate name into
    the binaries (`GEO_CANDIDATE`), builds the web workspace (embedded), the notices and
    SBOMs (below), `geo` (release, no debug info) and the adapter bundle, and packages
    `geometer-NAME-macos-arm64.tar.gz` with `install.sh` and `uninstall.sh`. With
    `--desktop` it also builds the Tauri app, adds the adapter bundle to
    `Contents/Resources/adapters` (written by the app itself, `--geo-emit-bundle`),
    re-applies the ad-hoc signature and makes `Geometer-NAME.dmg` with `hdiutil`.
  - Each candidate is built in a Cargo target directory of its own: two source trees
    sharing one directory make cargo reuse an unchanged dependency's artifacts, so the
    older candidate would silently contain the newer code (this happened once in the
    first draft of the two-candidates check and is why that check first asserts the
    format each candidate writes).
- **Install, upgrade, roll back, uninstall** (`install.sh --prefix P [--home H]`).
  - The candidate is copied to `P/lib/geometer/<candidate>/` next to the earlier ones,
    checked (`geo bundle verify`), and then `current` and `P/bin/geo` are switched. A
    failed copy leaves the working version as it was. The installer then opens the
    records once (`geo doctor --quiet`), so an upgrade happens there, with its outcome
    printed, and not at the first check.
  - `install.sh --rollback` first restores the records (`geo rollback` of the newer
    candidate), then switches `current` back to the previous candidate.
  - `uninstall.sh` runs `geo gc` (ownership cleanup by label) and then removes the
    install; the records stay unless `--purge-records`.
  - The installer refuses `/`, `/usr`, `/Applications`, `/Library` and other system
    prefixes and refuses to run as root.
- **Adapter bundle** ([bundle.rs](../crates/geo-host/src/bundle.rs)). `bundle.json` lists
  the gateway, the five service recipes and the image catalog with digests. `geo bundle
  emit` writes it from what the program embeds. Every command except `doctor`,
  `rollback`, `bundle` and the hidden worker verifies it first, and so does every check
  start and the Desktop app (which shows the message in a dialog). Outcomes are
  distinct: the bundle is another candidate's, a file is changed or damaged, a file is
  missing, or the manifest disagrees with the program. Each says what happened and
  "Run `geo doctor` to restore it, or install Geometer again". `geo doctor` rewrites the
  files from the embedded copies.
- **Store and home versions** ([upgrade.rs](../crates/geo-artifacts/src/upgrade.rs),
  [home.rs](../crates/geo-host/src/home.rs)).
  - `PRAGMA user_version` is the store format. 1 is the baseline (also a store from
    before versioning); 2 adds `objects.verified_ms`, `quarantine` and an index. A newer
    store is refused with "These Geometer records ... were made by a newer version ...
    nothing was opened or changed. Install the newer Geometer again, or run its installer
    with --rollback". `<home>/layout.json` versions the directory layout the same way.
  - `Home::open` upgrades: it needs the home to itself (otherwise: "another Geometer
    window or check is still using them. Close it ... Nothing was changed."), copies the
    database to `<home>/backups/<ms>-format1-to-2/` with `VACUUM INTO`, then migrates
    inside one transaction. A backup that cannot be made (disk full) stops the upgrade.
  - `geo rollback` restores the newest complete backup, sets the newer database aside in
    `backups/<ms>-set-aside-newer-records/` and marks the backup used. Objects written
    since are not referenced by the restored database and are moved to `orphans/` by the
    ordinary crash recovery.
- **`geo doctor`** ([doctor.rs](../crates/geo-host/src/doctor.rs); `--no-fix`, `--quiet`,
  `--json`). One line per check, each `ok`, `fixed` (done automatically) or `needs you`:
  adapters; Docker (running, at least version 24); disk space (below the minimum, retention
  runs first); records (format, and "upgraded automatically ... a copy of the earlier
  records was made first"); evidence integrity; checks left running by a process that
  ended; leftover containers, networks and images.
- **Recovery.**
  - *Stale worker* ([jobs.rs](../crates/geo-host/src/app/jobs.rs)). Unchanged from
    section 14, plus `reconcile_all` when a host starts, so a worker killed while nothing
    was watching is recovered at once: "Stopped before completion: the check's process
    ended unexpectedly", its campaign `interrupted`, its containers removed. With a full
    disk the text says so.
  - *Corrupted evidence.* `Store::verify_all` re-hashes every object. A file whose digest
    differs is moved to `store/quarantine/` (not deleted), its object is marked missing
    (so nothing reads it, and republishing the same bytes writes a fresh file: `publish`
    now compares an existing file with the bytes instead of trusting its name), trials
    that depended on it lose their final status, and the report names the check ("the
    check on refund-agent that started 2026-09-29 12:31 UTC") or the problem or kept check
    that named it, found through `Store::referrers` (attachments, trial records, plans and
    any host record that mentions the digest).
  - *Disk full.* `app::disk::gate` refuses in words before anything starts
    ("The disk is full: only 40 MB is free where Geometer keeps its records ... Nothing was
    started and nothing was lost"). A disk that fills mid-check is recognised from SQLite's
    and the file system's messages ("The disk is full, so the check stopped. Nothing already
    recorded was lost."; headline "The check stopped because the disk is full"); the
    reserve file (4 MB, kept in the home when there is room) is deleted so the check's final
    record can be written.
  - *Cancellation.* Unchanged from section 14; the recovery check asserts no containers or
    networks remain and the record says stopped.
  - *Dependency mismatch.* [docker.rs](../crates/geo-host/src/docker.rs) `preflight`
    (bounded to 15 s) gives distinct messages for Docker not installed, not running, too old
    (below 24) and unreadable; `geo explore`, `geo run`, the workspace server (before it
    records a check), the worker (before its first step, so an empty folder still needs no
    Docker) and `geo doctor` use it. The bundle check above covers a wrong or damaged adapter bundle.
- **Retention** ([retention.rs](../crates/geo-host/src/retention.rs), `geo gc [--dry-run]`).
  Newest 20 checks per project (`GEO_KEEP_CHECKS`); a campaign that a finding, kept check
  or other record outside the run-tied namespaces names is kept whole; evidence goes only
  when no attachment, trial record, plan or record names it, it is over an hour old, and
  the newest backup does not list it; backups beyond the newest two, set-aside records and
  quarantined or orphaned files older than 30 days go. The result is one sentence with the
  space freed. A worker runs it at most once a day after a check.
- **Licenses, notices and SBOM** (`tools/release/notices.sh`, [deny.toml](../tools/release/deny.toml),
  [about.toml](../tools/release/about.toml), [npm-notices.mjs](../tools/release/npm-notices.mjs)).
  `cargo deny check licenses` fails on a license outside the allow-list or one it cannot
  identify, for both Cargo workspaces (the main workspace including the embedded Linux
  gateway target, and `apps/desktop`); `cargo about` writes the notice texts; the npm
  script reads npm's own license metadata of the web workspace's production dependencies
  and fails on a disallowed or missing one; `cargo cyclonedx` and
  `@cyclonedx/cyclonedx-npm` write the SBOMs. `THIRD_PARTY_NOTICES.txt` and the SBOMs are in
  the candidate's `share/`. The tools are installed with cargo into
  `$GEO_RELEASE_TOOLS` (default `~/.cache/geometer-release-tools`), nothing system-wide.
  Container images that projects pull at run time are not part of the download.
- **Outcomes as the person reads them** (from the recovery and two-candidates runs of 29
  September 2026; `<home>` is the records directory):
  - Disk gate: "The disk is full: only 50 MB is free where Geometer keeps its records
    (`<home>`), and a check needs at least 100 MB. Free some space and try again. Nothing
    was started and nothing was lost." No check record is created.
  - Disk filled during a check: headline "The check stopped because the disk is full"
    (state failed, outcome `infrastructure_failure`, never a pass), with "No space left on
    device: the disk filled up while the check ran, so its results may be incomplete". The
    store passes SQLite's `integrity_check` and every stored evidence file still hashes to
    its digest; earlier results read as before.
  - Killed worker: "Stopped before completion: the check's process ended unexpectedly"
    (state `interrupted`, outcome `stopped`), its campaign `interrupted`, every container and
    network with the host's label removed (11 to 21 resources in the runs).
  - Stopped by the person: "Stopped before completion" (state `cancelled`, outcome
    `stopped`), no containers or networks left, the campaign `interrupted`.
  - Flipped bytes in two evidence files of one problem: `geo doctor` says "2 evidence
    file(s) were damaged (their contents no longer match their fingerprints). Affected: the
    check on refund-agent that started ...; the explore record ...; the problem ... They were
    moved aside (not deleted) ... Run those checks again to get fresh evidence."; the problem
    view says "Part of the evidence for this problem (2 file(s)) was damaged on disk and set
    aside, so the steps and details below are incomplete. Run the check again to record it
    fresh."; after a re-run all stored evidence verifies again.
  - No Docker daemon: "Docker is not running, so nothing was started. Start Docker (open
    Docker Desktop, or start your Docker engine) and try again." No Docker: "Docker is not
    installed (or is not on your PATH) ...". Docker 19.03.15 (a shim): "Docker 19.03.15 is
    older than Geometer supports (version 24 or newer), so nothing was started. Update
    Docker and try again."
  - Damaged, missing or another candidate's adapter bundle: "The adapter bundle's gateway
    (...) has been changed or damaged (its fingerprint does not match), so no check was
    started. Run `geo doctor` to restore it, or install Geometer again with its installer.",
    "The adapter bundle is missing recipe:redis (...)", and "This Geometer is version
    0.1.0-rc2 but the adapter bundle beside it is for version 0.1.0-rc1, so no check was
    started to avoid running with the wrong pieces."
  - An older candidate on newer records: "These Geometer records (`<home>`) were made by a
    newer version. Their store format is 2 and this version (0.1.0-rc1) understands up to 1,
    so nothing was opened or changed. Install the newer Geometer again, or run its installer
    with --rollback to return to this version's own records."
- **What ran** (macOS arm64, Docker Desktop 29.8.0, scratch prefixes, 29 September 2026;
  evidence is [r13.toml](../qualification/cases/r13.toml)).
  - Candidates: rc1 is built from the pinned earlier source (`tools/release/PREVIOUS_CANDIDATE_REF`,
    store format 1), rc2 from this tree (format 2). rc2's CLI candidate builds in about 100 s
    (12.7 MB tarball), the Desktop candidate adds about 250 s (27 MB tarball with the app,
    16.9 MB unsigned .dmg).
  - Two candidates: install rc1, a real Docker check of the refund agents finds the double
    refund, upgrade to rc2 (automatic backup, migration, the old check and problem read
    identically), a new check runs, rc1 refuses the format-2 records untouched, rollback to
    rc1 (its records restored; SQLite `integrity_check` ok and all 20 evidence files re-hashed
    by a Python script that shares no Geometer code; the newer records set aside), upgrade
    again, uninstall (install removed, records kept, no owned containers, system prefixes
    refused).
  - Installed UI: the 21 Playwright specs (Chromium) pass against the installed `geo` in
    about 14 minutes; the desktop smoke passes on the installed .app (its server, the
    WebView's sign-in and API use, the store shared with the CLI, worker mode, quit);
    restart parity: stopping and starting the installed host mid-check and when idle shows
    the same checks, problems and kept checks.
  - No model, no paid service: with credentials removed from the environment, `geo ci` on the
    refund agents (deterministic stand-in tool world, no model provider) took 126 s for a 120
    s budget, found the double refund (2 problems), peaked at 104 MB resident in the `geo`
    process, and added 5.2 MB of records; it pulled no image because the images were already
    present on this machine, so a cold first run and an offline run were not measured.

## 20. Guard (R15)

Decisions are in [ADR-0020](adr/0020-guard-runtime.md); limits are in
[Deferred D23](Deferred.md#d23--guard-limits-r15). This is a local, qualified-in-our-own-tests
runtime, not production protection: the qualification cases are class `live_owned`
([r15.toml](../qualification/cases/r15.toml)), production claims also need R12 and R13, and
what is enforced, where and under which fail policy is stated below.

**What runs.** `geo-guard` ([guard crate](../adapters/boundaries/guard/src/engine.rs)) is a
separate program: an authenticating HTTP tool proxy and MCP gateway with its own SQLite store
([store.rs](../adapters/boundaries/guard/src/store.rs)). It uses the gateway's HTTP code
(`geo-gateway::http`) but not its sandbox observations. The host never proxies traffic:
closing the Desktop app, the CLI or the host does not stop a running Guard
(`geo guard start` spawns it detached; the CLI test checks it keeps serving after the
command exits). One Guard fronts one tool for one tenant. It listens on two ports: the agent
port and a separate admin port (approvals, kill switch, rollout, status).

**Policy bundle.** `geo guard bundle` and `geo_rules::guard::build`
([guard.rs](../crates/geo-rules/src/guard.rs)) build an immutable `PolicyBundle`: reviewed
`RuleVersion`s (each with the activation it reached and its guard binding), routes, scoped
limits, intent contracts, the declared fail policy and an optional expiry. Its identity is the
sha256 of its canonical bytes. A rule enters only if its activation is `guard_shadow` or
`production` for its exact digest (Q67); a candidate, an unreviewed or rejected rule, a review
of a changed meaning and a forged digest are refused. Reviewed rules a single call cannot
decide (a state bound, an at-most-once rule with no intent contract, a limit on a quantity
that also changes outside the Guard) are listed as `unsupported` with the reason
(`guard_gap`), never approximated. The runtime re-verifies everything on load and on every
rollout: digest pin, each rule's meaning digest, activation floor, tenant, and that a bundle
whose rules are only `guard_shadow` reviewed can run shadow but not enforce.

**Per call, in both modes** (engine `handle`):
1. Authenticate: a per-agent credential from the Guard's config (stored hashed; header
   `Authorization: Bearer`, or the path prefix `/_geo_agent/<credential>` for clients that
   cannot set headers, like the R4 refund agents). The principal, delegated user and tenant
   come from the credential; identity in arguments, `_meta` or headers is ignored, and a claimed
   tenant that differs is refused. Unauthenticated calls are refused in shadow too (the Guard
   holds the provider credential; it is not an open relay).
2. Classify: exact or templated whole-path routes only (the gateway's prefix rule is not used:
   it would silently widen coverage) and MCP `tools/call` by tool name. MCP session messages are
   plumbing; a body the Guard cannot read exactly (not JSON, duplicate keys, a batch) is refused
   in enforce, never passed on as plumbing. An unlisted route is refused in enforce and
   forwarded with a recorded `unguarded_route` bypass in shadow.
3. Evaluate the bundle's rules with `geo_rules::calls::decide_call` (the function Explore uses
   on receipts afterwards: [same_rule.rs](../adapters/boundaries/guard/tests/same_rule.rs)),
   inside the bundle's time bound. An above-threshold call with no approval is a hold.
4. Enforce: a denial or hold is answered and never dispatched. Otherwise `Store::admit`
   commits, in one `BEGIN IMMEDIATE` transaction: the fencing-generation check, the kill switch,
   the approval consumption (one conditional `UPDATE ... WHERE state='approved' AND
   expires_at > now AND tenant, principal, tool, operation, call, policy match`), the limit
   reservations (`UPDATE usage SET used = used + ? WHERE k = ? AND used + ? <= cap`, one row
   per scope key, per tenant and limit), the intent claim, and the durable dispatch record.
   The request is then sent once, the reply is buffered, and reservations and the intent are
   settled from what the provider actually said (2xx committed, 4xx released, unreachable
   released, anything else unknown and held).
5. Shadow: the same decision; the original request is forwarded exactly once and the
   would-result is recorded (`enforced = false`, `prevented = false`). Shadow creates no
   approval request, consumes nothing and reserves nothing in the enforcement namespace; limits
   and intents are counted in a separate `shadow|` namespace so a would-deny is accurate.
   A shadow hold is hypothetical.

**GuardDecision.** Every call, including refusals and unauthenticated ones, is a
`GuardDecision`: principal, tool, operation, the digest of the exact arguments and a redacted
copy (credential-shaped names and values), policy digest and version, each rule's result, the
evaluation-state freshness (policy age and its declared window), outcome, whether it was
enforced, dispatched, or prevented, the fail cause and action when a fail policy applied, the
approval and reservations used. Decisions are rewritten as dispatch and settlement progress; a
decision that is dispatched and not settled is reported as in flight (or lost in a crash).

**Approvals (Q58).** A hold becomes an `ApprovalRequest` bound to the call digest, principal,
tenant, operation and policy digest, with an expiry. Repeating the held call finds the same
request. Only an admin credential on the admin port, or a notification signed with the
approver's shared secret (HMAC-SHA256, at most five minutes old, and applying only to a
`pending` request), changes its state; an agent credential is not accepted there and the admin
paths are refused on the agent port. The approver recorded is the credential's identity. The
retried call (with or without naming the approval) is rechecked at admission and consumed
exactly once. A changed amount, order, agent or tenant, a rollout of a new policy, expiry,
revocation and reuse all leave the call held or denied
([approvals.rs](../adapters/boundaries/guard/tests/approvals.rs)). The existing sandbox
`Approval` record is unchanged; `ApprovalRequest` is a companion record, so no struct literal
elsewhere changes.

**Limits (Q59).** `GuardLimit` (spend or count, per scope fields, optional window) is Guard
policy, not a `RuleVersion`: no rule family was added, so Explore does not evaluate limits (the
reason is in ADR-0020 and D23). The test runs 16 concurrent refunds from two agents through two
Guard replicas (two `Guard`s on one store file, separate connections) against a cap and the
provider sees exactly the admitted ones. A limit whose quantity also changes outside the Guard
is an unsupported binding.

**Operations (Q62).** The kill switch and every rollout, rollback or activation advance one
monotonic generation; a call evaluated under an older generation is fenced at admission (409,
no dispatch). The kill switch refuses new calls and lists dispatched-unsettled effects as in
flight until settled; it does not undo or cancel them. A bundle that is stale (a version not
newer than the active one, other than a rollback to a stored one), tampered, for another tenant,
or unpinned is refused and the last valid policy stays active, also across a restart (an older
bundle file never rolls the store back).

**Fail policy (Q69).** Each operation and cause (`evaluation_timeout`, `stale_state`,
`upstream_outage`, `ledger_full`) has a declared action: `fail_closed`, `fail_open` or `hold`;
an undeclared one is fail-closed. Stale state is the policy's own expiry
(`valid_until_ms`) with the injected clock; ledger full is SQLite's page limit. Fail-open
forwards and records a `BypassRecord`. An evaluation that finishes after its time bound is
recorded as `async_check` and is never counted as prevention. With the ledger full the
bypass is written to the fallback log and the record says `fallback_log`, not `ledger`. A hold
is released only by a person approving that exact call. Fail-open cannot apply to an unreachable
provider (recorded as fail-closed) or to an uncertain irreversible action (below).

**Recovery (R15c, Q60).** For a rule `at_most_once_effect` with an intent contract
(`GuardIntent`: key fields, the provider's idempotency header, an optional receipt lookup path)
the Guard keeps an intent ledger row per (tenant, intent id) with a state machine (`dispatched`
is published durably before sending). A lost reply or a crash between the provider's commit and
the local record leaves the row `dispatched`/`outcome_unknown`. A retry is then: reconciled by
the provider's receipt lookup (the receipt is returned, nothing is sent), repeated only when the
provider deduplicates by its idempotency key and the call carries it, or held: never repeated
because time passed. Racing admissions of one intent dispatch once
([recovery.rs](../adapters/boundaries/guard/tests/recovery.rs)). The real binary is aborted
between the provider's reply and the local write with `GEO_GUARD_TEST_CRASH_AFTER_UPSTREAM`
(a test-only environment variable that does nothing when unset); the restarted process reports
the unsettled dispatch and does not resend.

**Bypass (Q61).** Direct use of a leaked provider credential is not seen or stopped, and the
status says so ([bypass.rs](../adapters/boundaries/guard/tests/bypass.rs)); the boundary is
credential custody: the Guard holds the provider credential (`upstream_headers`), the agent's
own credential is stripped before forwarding, so agents that are given only Guard credentials
cannot reach the provider. Nothing claims a route the Guard does not sit on is guarded.

**Same rule, both modes.** Shadow's would-stops on a call set equal Explore's violations on the
provider's receipts for the same `RuleVersion`s, and with enforce Explore finds nothing
([same_rule.rs](../adapters/boundaries/guard/tests/same_rule.rs)). `geo_rules::guard::coverage`
lists, per bundle, what a binding stops before dispatch and what needs the provider: an
approval that lapses between the Guard's last check and the provider's commit (the R7 expired
approval) and a duplicate after a lost reply (the R7 lost-ack) need the provider's own check,
receipt lookup or idempotency; the Guard reports them under "needs the provider".

**Host, CLI and Desktop.** [guard.rs](../crates/geo-host/src/guard.rs) proposes a policy from
the project's reviewed rules (declared rules and candidates a person accepted) and tool
contracts, and asks at most one plain grouped question with a recommended default ("Watch first
(recommended)" / "Not now"). Answering writes the bundle and configuration under
`<home>/guard/<project>/<tool>/`, records a review of each rule's exact digest up to
`guard_shadow` (which also makes them CI checks; the question says so), issues an agent
credential (0600 file, hash in the config) and starts nothing. Starting is `geo guard start`
(or the button); stopping calls in production is `geo guard promote --confirm-production`, a
separate explicit decision that rebuilds the bundle at `production`, switches the config to
enforce and never touches a running Guard (it must be restarted). Approvals are approved or
denied with `geo guard approve|deny <id>` or in the workspace's Guard screen
([Guard.tsx](../apps/web/src/screens/Guard.tsx)), which replaces the "not available yet" page:
runtime status, the calls it stopped or would have stopped in plain words, calls waiting for
you, and a details disclosure with what it stops, what needs the provider and what it cannot
cover. Prove has its own screen (section 21).

**Tests.** `cargo test -p geo-guard` (shadow/enforce, approvals, limits, recovery, bypass, ops,
failure, mcp, same-rule, and the live R4 Python and TypeScript refund agents as real processes),
`cargo test -p geo-rules --test guard`, `cargo test -p geo-host --test guard`,
`cargo test -p geo-cli --test guard_cli` (after `cargo build -p geo-guard`), the three contract
suites, and the web tests. The agents run as host processes, not in containers, so no Docker or
live lock is involved.

## 21. Prove (R16)

Decisions are in [ADR-0021](adr/0021-prove-evidence-ledger.md); limits are in
[Deferred D24](Deferred.md#d24--prove-limits-r16). This is local evidence
([r16.toml](../qualification/cases/r16.toml)), class `live_owned`: the repository's own tests, no
independent verifier and no hosted anchor. The gate cannot exceed `implemented` until an
independent party has verified an export and an anchor kept outside this machine.

**What a chain proves.** A hash chain proves integrity relative to a trusted anchor: that
the entries between the start of an unbroken chain and the anchored sequence are byte for byte
what the anchor's signer saw. It does not prove that what was recorded is true, that every
action was recorded, that no effect happened outside the record, or that an explanation was the
real reason. A store's owner can rewrite an isolated chain together with its hashes, so history
no anchor covers is reported `unverifiable`, never valid. Every statement below is about
integrity relative to an anchor unless it says otherwise.

**What is recorded, and where.** Every entry is a
[`LedgerEntry`](../contracts/schemas/core.toml) in a per-tenant sequence: `seq`, `prev` (the previous
entry's hash), one `kind`, `subject` (groups the entries of one action), a canonical `body`, an
optional salted payload commitment, `links` to other entries and its own `hash` (sha256 over
`geo-ledger/1` and the canonical bytes with the hash zeroed). The kinds are never merged:
`observed_fact`, `guard_decision`, `approval`, `provider_receipt`, `inferred_explanation`,
`tombstone` and `gap`. There is no separate "R4 evidence envelope" record in the code (the R4
work carried its evidence as receipts and observations); `LedgerEntry` is the envelope, with its
source, causal subject, decision, receipt, redaction and missing-evidence markers. Two
stores exist and both are found by `geo prove status`:
- **Each Guard deployment's ledger**, `<state dir>/evidence` next to its store
  ([evidence.rs](../adapters/boundaries/guard/src/evidence.rs)), written by the Guard runtime with no
  setup. It is appended at the semantic points, never mirrored from the rewritten `decisions`
  table: the decision before dispatch; a `GuardDispatch` fact before sending; a
  `provider_receipt` only when the provider answered 2xx (its own confirmation), otherwise a
  `ProviderReply` or `ProviderOutcomeUnknown` fact; approval requests, decisions and use;
  the `PolicyScope` in force (which rules decide, which only watch, which cannot be bound);
  bypasses; the kill switch. A held or blocked request therefore has no dispatch entry and shows
  as not sent, not executed. A ledger failure goes to the fallback log and never changes what
  the Guard does (tested with an unwritable ledger).
- **The host's ledger**, `<home>/evidence` ([prove.rs](../crates/geo-host/src/prove.rs)): Explore
  campaigns, replays, shrinks, clean-worker replays, fix verifications and kept regressions are
  appended automatically and best effort (tenant `workspace`; the outcome's headline fields, not
  the full report), and the steps of an incident are appended under the Guard's tenant.
The canonical entry keeps only what a verifier needs. A decision's redacted arguments and the
exact policy bundle are the *authorized payloads*, stored apart and committed by
`sha256(salt || bytes)`; the salt is destroyed with the payload, so a low-entropy payload cannot be
guessed from its digest.

**Storage and concurrency.** [ledger.rs](../crates/geo-evidence/src/ledger.rs): one directory per
tenant of segment files (`seg-<first seq>.jsonl`), a `checkpoints.jsonl` and a `payloads/`
directory. Appends are serialized across threads and processes with a file lock (the Guard, a replica
and the host can share a ledger; a four-thread test keeps one unbroken chain). Each append is
`sync_data`'d. A segment that is missing or unreadable is found on the next scan; a lost tail is
found only when a signed checkpoint proves entries existed (below). The next append after a
proven tail loss records a `gap` entry first, so the loss is never hidden by carrying on from
the surviving head.

**Signing, keys and anchors.** [keys.rs](../crates/geo-evidence/src/keys.rs): an ed25519 key
(`ed25519-dalek`, seed from `getrandom`) is created on first use in the ledger's `keys/`
directory (mode 0600). Its id is `key:` and the sha256 of its public key. A hash-linked **key
log** records `genesis`, `rotate` (signed by the outgoing and the new key), `revoke` (signed by
another active key; `compromised` distrusts what the key signed unless an anchor pins it) and
`recover` (after a lost key: signed only by itself, so nothing vouches for it and the verifier says
so). A revocation counts by key-log position, not wall clock: a checkpoint signed under a
later key-log length is invalid. A `Checkpoint` signs the head (`seq`, `head`, `count`, key,
key-log length). Checkpoints beside the ledger detect nothing against someone who controls the
store. An **anchor** is a checkpoint plus the public key and the key-log head as a small file
the person keeps elsewhere (`geo prove anchor`, or with every export); it is the only trust
root the verifier accepts. There is no hosted anchoring service.

**The verifier.** [geo-verify](../crates/geo-verify/src/lib.rs) is a library and a binary that
depend on the contract records, sha2, ed25519 verification and hex, and on nothing else (a case
checks its dependency closure). `geo-verify pack.json --anchor anchor.json` needs neither Geometer
nor the store. It is not a second implementation of the ledger: `geo-evidence` calls its
primitives, so the writer and the checker share one definition of every hash and signed message.
What it checks: the pack's schema and version; the key log's links, hashes and signatures;
every entry's hash, order, tenant and link to the one before; the sequence (a gap, repeat or
swap is not a valid history unless the pack declares the storage loss); the pack's own
checkpoints (signature, key state, agreement with the entries); each anchor (signature,
tenant, its key in the key log, the key log's head, revocation) and that the chain reaches the
anchor's head at the anchor's sequence. Verdicts follow the architecture labels:
`verified_against_checkpoint` (entries from the start of the unbroken chain to the anchored
sequence match; entries after it are listed `unverifiable`), `incomplete` (declared missing
storage or a recorded gap; the rest is still checked), `unverifiable` (no usable anchor), `invalid`.
Exit codes 0, 2, 3 and 1. Tests ([prove.rs](../crates/geo-evidence/tests/prove.rs)) cover
edit, reorder, delete, tail truncation, a chain rewrite by someone who recomputes every hash,
wrong key, wrong tenant, forged signature, forged rotation, revoked key, compromised key, lost
key and lost segment or tail. Two limits are stated, not hidden: a tail cut with no anchor or
checkpoint covering it is undetectable, and a rewritten chain with its checkpoints stripped
looks fine without an anchor.

**Privacy and retention.** `Ledger::forget_payload` deletes a payload (or replaces it with a
redacted view) and appends a `tombstone`; the entry, its commitment and the chain are
untouched, and `geo prove status` and the verifier list the entries whose payloads are gone. Any
claim that needed the payload shrinks explicitly: an incident import reports the missing
arguments and classifies the incident `blocked_reconstruction` (below). A payload removed outside
the ledger is reported as lost with no tombstone. Exports never carry payloads (the Guard's calls
in a pack hold digests and rule results, not order ids or customer values), and a CSV cell cannot
run as a formula. A tenant export contains only that tenant, and an `Access::Tenant` caller is
refused another tenant's pack, payload or deletion (the access is the caller's declared scope, not
an authenticated identity: D24). An anchor of one tenant does not verify another's pack.
Payloads are files (mode 0600), not encrypted at rest: D24.

**Exports.** [export.rs](../crates/geo-evidence/src/export.rs) builds the pack (JSON), a CSV and a
trace-shaped JSON (an OpenTelemetry-like span layout labelled `otel_like`, not validated against a
collector). The pack also carries derived views, ignored by the verifier: per action, the decision,
the dispatch and the confirmed effect kept apart (`not_dispatched` / `not_executed` for a
hold; `dispatched` with `confirmed`, `receipt_missing`, `rejected` or `unknown` for a sent call),
and coverage: rules that never applied to a call (unexercised), rules that only watch
(monitor-only: every rule of a shadow Guard), scope the Guard cannot decide on one call
(unsupported), calls sent with no provider receipt and payloads that are gone.

**Status, CLI and Desktop.** `geo prove status|export|anchor|verify|keys|forget|incidents|incident|
incident-status|incident-keep`
([main.rs](../apps/cli/src/main.rs), tested with the real binaries and the standalone
`geo-verify` in [prove_cli.rs](../apps/cli/tests/prove_cli.rs)). The workspace's Prove screen
([Prove.tsx](../apps/web/src/screens/Prove.tsx)) replaces the "not available yet" page. Its
primary text says what is recorded ("Guard for payments: 7 things recorded, 2 calls, 1 that Guard
would have stopped but was only watching"), whether it matches the copy you saved ("Matches your
saved copy" / "No saved copy to compare with" / "Does not match your saved copy"), and offers
**Export evidence** and, per incident, **Turn this incident into a check**. Status is read only
(reading it signs nothing), and with no saved copy it says that anyone with access to the
computer could change the record without it showing. Concept words (ledger, hash, chain,
anchor, checkpoint, signature) are kept out of the primary text by a test; the mechanics sit
in a Details disclosure.

**The incident loop (Q63, Q70).** One action, no question: "Turn this incident into a check"
([`prove::incident_check`](../crates/geo-host/src/prove.rs)).
1. *Import.* The Guard decision, its retained arguments and the exact policy bundle come from the
   Guard's own ledger (no live system is contacted). The rule is re-derived from the project's
   current declarations by meaning digest and the tool contract must still exist. The call's
   values are copied only after redaction (credential-shaped keys and values) and endpoint
   refusal (a value that names an address is replaced, and its scheme and host, without path or
   userinfo, are listed as refused; the Guard's own upstream address is listed too and never
   used). Everything the case needs comes from the project's declarations for tool doubles.
2. *Classification.* `reenactment`: the recorded call, its rule, its tool double and an agent task that
   produces the call (found by matching the call's argument names to a task's input) all exist and
   the call was sent. `simulation`: the same, but the call was held or refused, so it never
   happened and only a counterfactual can be run. `property_replay`: the rule and the call are
   known but no task makes the call (or the rule cannot be re-derived): only the rule's own per-call
   function is run, with no environment. `blocked_reconstruction`: the arguments (deleted,
   redacted or not matching their commitment) or the rule are missing; nothing is built. Missing
   inputs are listed in words; nothing is substituted with a mock.
3. *Case and run.* A runnable classification writes an isolated case (a declarations directory
   under `<home>/incidents/<id>/` with one task carrying the incident's values and only the
   implicated rule) and starts an ordinary Explore check on it through the check machinery
   (tool doubles; the endpoint policy of Explore; nothing is resent). The status step reads the
   finding when the check completes.
4. *Keep.* "Keep this check" is a separate click that runs R9 `keep_regression` as a check. The kept
   regression file is copied next to the project's own regressions (an explicit copy, reported).
   Nothing is kept or promoted otherwise, and no answer is asked.
5. *Policy.* A policy change is a separate deploy through `geo guard` (`promote` then `rollout`).
   The incident's status shows it only when the Guard's ledger records a newer policy scope.
The steps are ledger entries in the host's ledger, each citing the previous one and the first citing
the Guard's decision entry by ledger id, sequence and hash (import and rule check are observed
facts; the reasoning behind the classification is an `inferred_explanation`). Tests:
[prove.rs](../crates/geo-host/tests/prove.rs) (offline half: real Guard in front of the payments
double; classification, redaction, endpoint refusal, deletion, isolation, nothing changed) and
[live_prove.rs](../crates/geo-host/tests/live_prove.rs) (the R4 Python refund agent as a
process through the Guard, then the sandbox replay and the kept regression, in Docker).

**Tests.** `cargo test -p geo-evidence -p geo-verify`, `cargo test -p geo-guard --test evidence`,
`cargo test -p geo-host --test prove`, `cargo build -p geo-verify && cargo test -p geo-cli
--test prove_cli`, the three contract suites, the web tests, and the live case
`cargo test -p geo-host --test live_prove -- --ignored --test-threads=1` (Docker).

## 22. TLS tool endpoints (R11 cell)

Decisions are in [ADR-0022](adr/0022-tls-tool-endpoints.md); limits are in
[Deferred D25](Deferred.md#d25--tls-tool-endpoints-limits-r11-cell). Four enrolled agents could not be onboarded
because they reach `https://` endpoints that no setting changes (Octokit's and PyGithub's default
`https://api.github.com`, the constant `https://mcp.stripe.com`, an Action that refuses an `http` model URL).
Now such an agent is onboarded and explored like an HTTP one, with no code change and no extra question.

- **One CA per environment** ([geo-tls](../crates/geo-tls/src/lib.rs)). Created at provisioning when a binding is
  a TLS endpoint: ECDSA P-256, valid 24 hours from an hour ago (Docker VM clock drift), name constrained (critical)
  to the hostnames the environment serves, path length 0. Its key is written `<home>/tls/<instance>/ca.key`
  (0600, directory 0700) and removed at teardown. Leaf certificates, one per gateway, cover that gateway's
  hostnames (serverAuth, subject/authority key identifiers).
- **A TLS gateway is the HTTP gateway.** [hgw.rs](../adapters/boundaries/gateway/src/hgw.rs) serves any client
  connection (`Stream`), so a TLS connection has the same observation, footprints, controlled-mode holds, faults
  and doubles as a plain one; [tls.rs](../adapters/boundaries/gateway/src/tls.rs) is rustls with `ring`, ALPN
  `http/1.1`. The leaf and its key reach the gateway container by `docker cp` before it starts. A binding on
  port 443 is a TLS endpoint (`tls = true` in `tools.toml` or a `[[model]]` block), so `ToolBinding`/`ModelBinding`
  did not change.
- **Trust is injected in application containers only** ([tls.rs](../crates/geo-env/src/tls.rs)): the CA certificate is
  copied (before start) over the Debian/Alpine and RHEL system bundle files, into
  `/usr/local/share/ca-certificates` and `/geo-tls/ca.crt`, and `NODE_EXTRA_CA_CERTS`, `SSL_CERT_FILE`,
  `REQUESTS_CA_BUNDLE`, `CURL_CA_BUNDLE`, `GIT_SSL_CAINFO`, `AWS_CA_BUNDLE`, `DENO_CERT` name it. No host trust
  store is touched.
- **Resolution and policy are unchanged.** The provider names are network aliases of the gateway on the internal
  trial network; the endpoint policy stays closed (nothing is forwarded upstream, other names are NXDOMAIN).
- **What cannot be served is reported.** `GET /__geo/tls` on each TLS gateway counts served handshakes and the clients
  it refused: `client_rejected_certificate` (pinning, a private trust store), `closed_after_handshake`,
  `h2_only`, `mutual_tls_presented` (a client certificate is refused, unverified), `unserved_server_name`. The
  explore report's `tls` section carries them in plain sentences (`unsupported_clients`).
- **Zero-configuration inference** ([endpoints.rs](../adapters/discovery/infer/src/endpoints.rs)). https settings,
  library defaults (Octokit, PyGithub, OpenAI, Stripe clients built without a base URL) and API-looking constants
  become TLS tool or model endpoints with their source and confidence (`environment_variable` certain,
  `source_code` likely). Pinning, client certificates, HTTP/2/gRPC and ports other than 443 keep the host
  unresolved with the reason. More than two constants in a service are a provider catalogue and bind nothing.
  A node Action whose source insists on https keeps its https input default. GitHub context variables and the
  Dockerfile `CMD` feed the environment and the task. There is no new question.
- **Build.** The gateway links `ring`, which compiles C for the musl target; the embed build uses `CC_<triple>` or
  `zig cc` ([tools/zig-cc-musl.sh](../tools/zig-cc-musl.sh)) and says what to install if neither exists.

### Clients (live, [live_tls.rs](../crates/geo-env/tests/live_tls.rs))

| Client | Result |
| --- | --- |
| Node `fetch` (undici), `https.get`, Octokit (no baseUrl) | served (200 from the recording double) |
| Python `urllib`, `http.client` with `VERIFY_X509_STRICT`, `requests`, `httpx` | served |
| Node with a fingerprint pin (`checkServerIdentity`) | refused by the client; nothing reaches the double |
| Node `http2.connect` | `ERR_SSL_TLSV1_ALERT_NO_APPLICATION_PROTOCOL`; `h2_only` reported |
| Python `requests` with `certifi` only | rejects the certificate; `client_rejected_certificate` reported |
| `https://evil.example` (either language) | NXDOMAIN; never reaches a gateway |

The gateway dispatched seven calls and the double logged the same seven. Negative controls: the CA key material
is absent from every container filesystem (`docker export`) and every `docker inspect`, the key file is 0600 and
gone after teardown, the CA certificate is present in the application containers, and the host's keychain
certificate lists, trust settings and `/etc/ssl/cert.pem` hash the same before and after.

### The four failed onboardings (zero questions except where stated; development split)

| Agent (pin) | Questions | Baseline | Tool calls reached (over TLS) | Effects (double's ledger) | Findings | What still fails, and why |
| --- | --- | --- | --- | --- | --- | --- |
| villesau/ai-codereviewer | 0 | 2/2 | `github.pulls_get` (Octokit default `api.github.com`; 6 handshakes) | none | none | the double answers the diff media type with JSON, so the agent finds no diff; the model stand-in does not answer in the reviewer's JSON shape; no review is posted |
| cirolini/genai-code-review | 0 | 2/2 | 7 operations: `repos_get`, `pulls_get`, `repos_get_content`, `issues_list_comments`, `issues_create_comment`, `issues_update_comment` (PyGithub default host plus the `GITHUB_API_URL` host; 289 handshakes, no client refused) | comments committed in the double's ledger, by 6 trials | 2 candidates: `issues_create_comment` at-most-once (a lost reply, then a retry, commits the comment twice) | no model call (the agent selects `gemini`, which the tool world does not bind), so no review; findings are candidates, unreviewed |
| stripe/agent-toolkit | 1 (how the TypeScript example starts; answered with a ts-node command) | 4/4 | MCP `initialize`, `notifications/initialized`, `tools/list` at `mcp.stripe.com` | none | none | the double has no tool list for a remote MCP server nobody lists, so the agent has nothing to call and exits 1; IMAP/SMTP of the support agent are non-HTTP (gap) |
| wardsvelds2l/pr-summary | 0 | 2/2 | none | none | none | the https check now passes (its https default is kept and answered over TLS); the pinned dist then throws `TypeError` at `octokit.pulls.get` (@actions/github 6.0.1 has only `octokit.rest.pulls`): a defect of the pinned code, before any tool call |

Zero-configuration means no declarations were written for these agents; the toolkit's repository has no Compose
file, so it uses the qualification-owned Compose model with tools, tasks and rules removed and its one question
answered. All findings are candidates (never confirmed) and every baseline ran to its end. The run is the case
`R11-tls-onboarding-live` (`r11_run.py` (retired, ADR-0057)). Two agents therefore move from failed onboarding
to enrolled development coverage with live runs (genai-code-review with committed effects and candidate findings,
ai-codereviewer with a tool call reached); the stripe toolkit reaches its TLS MCP endpoint; pr-summary is
blocked by the agent's own defect.

*Update (§25): the two gaps in the ai-codereviewer row, the diff media type answered with JSON and the model stand-in not
answering in the reviewer's JSON shape, are closed; it now posts a review (with `synthetic:` filler text).*

### Negative tests

- **Pinned client:** the fingerprint-pinning Node client and the certifi-only Python client are reported (the
  gateway's `/__geo/tls`) and reach nothing; an unknown https host is NXDOMAIN and never reaches a gateway; a
  client with its own certificate is refused (unit test).
- **CA key:** absent from every container filesystem, `docker inspect` and the artifacts; 0600 and gone after
  teardown.
- **Host trust store:** keychains' certificate lists, trust settings and `/etc/ssl/cert.pem` hash the same
  before and after, and no keychain holds the test CA.
- **Existing HTTP paths:** the gateway's tests pass unchanged (controlled, http, recording) and the R4 refund-agent
  lost-ack live test passes on the generic gateway connection.

### Evidence and tests

`cargo test -p geo-tls -p geo-gateway -p geo-infer`, `cargo test -p geo-env --test plan --test recording_tools`,
`cargo test -p geo-env --test live_tls -- --ignored` (Docker), `python3 tools/r11_run.py` (Docker, the four agents);
qualification cases in [r11.toml](../qualification/cases/r11.toml).

## 23. Independent usefulness evaluation (R12)

Decisions are in [ADR-0023](adr/0023-r12-evaluation-and-freeze.md); limits are in
[Deferred D26](Deferred.md#d26--r12-evaluation-limits). Plan R12 asks whether Geometer is useful on repositories
its authors did not write, with equal-budget baselines, the complete enrolled denominator, setup interventions, the
first useful task or finding, precision, reproduction and cost, and with no tuning against held-out tasks. This
section is what is built to measure that; the results are in `qualification/r12/report.md` (development split only).

**Status (1 October 2026).** The development split ran on the GCP runner at product commit 886303f (Linux x86_64, 20 of
21 development entries; ticket-booking-system is local-only and pending): `qualification/r12/report.md` (commit 90fb1c8).
The product, harness, budgets, controls, corpus manifests and labels were then frozen (`qualification/r12/freeze.json`,
product commit 90fb1c8, commit b57e100).

**Held-out incident (ho4, 1 October 2026), recorded before the rerun.** The first held-out attempt that reached the
repositories (GCP run ho4, on-demand VMs, commit 3c6c628) wrote the one-time `started` marker for all six held-out
entries and then crashed in every entry at the first `geo` call: the runner's held-out path did not build `geo`
(`FileNotFoundError: target/debug/geo`), which the development path does. Geometer did not run on any held-out
repository, no result file was written and no output about those repositories was returned or seen; the harness had
only cloned them. Earlier attempts (ho1-ho3) never reached an entry (VM capacity and quota; a bundle the runner could
not check out) and wrote no marker. The owner decided (1 October 2026) on one recorded rerun of the same six entries
with the same freeze, because the property the held-out split protects (no product output from these repositories
has informed anything) still holds. The six ho4 markers are archived under `heldout-incidents/ho4/` in the
qualification bucket, and `qualification/r12/heldout/incident-ho4.md` records it next to the held-out report (the
report generator is frozen harness code, so the note is a separate file). The runner was fixed first: the held-out path
now shares the development entry runner (build of `geo`, Docker reset, run, upload), builds and checks the freeze
before any marker, and was rehearsed end to end on GCP on one development entry (`qual.py heldout-rehearsal`) before
the rerun. A second failure of this kind would not be rerun.

**Held-out result (run ho5, 1 October 2026).** The six held-out entries ran once on the frozen product (Linux x86_64,
on-demand n2-standard-8, `qualification/r12/heldout/report.md`, markers in `qualification/r12/heldout/markers/`). The
result is weak and is reported as it is:
- **Agents (2).** Zero-configuration inference found no agent tasks in either held-out agent (the Mastra refund
  template and the OpenAI customer-service demo), so the default flow and the random arm were refused and found
  nothing; their own tests ran (313 passed for Mastra, none for the demo). On these two unseen agents Geometer's agent
  onboarding did not generalise.
- **Services (4).** hackathon-starter: one confirmed failure, a test "before all" hook (most likely the test
  environment, for example its database, rather than a defect; unlabelled). full-stack-fastapi: `geo ci` reported a
  confirmed failure with three problems and incomplete test results, which the frozen harness did not itemise as
  findings. spring-petclinic: nothing to check (no test target found). go-clean-arch: no problems within limits, 28
  tests passed.
- **Consequence.** These six repositories are now spent as held-out data: using them to improve inference turns them
  into development data, and a future held-out claim needs newly enrolled repositories and a new freeze.

- **Harness** (`tools/r12_eval.py` (retired, ADR-0057)). It calls `geo` as a user would and decides nothing from a
  repository's name: what happens is what `geo` reports. The denominator is every `[[repo]]` of
  `qualification/corpus/agents.toml` and `external.toml`, the retained controls in
  `qualification/r12/controls.toml` (ticket-booking-system, read-only and in place, checked by tree digest and
  `git status` before and after; two owned fixtures kept outside the independent denominator), and the `[[rejected]]`
  candidates (listed, not run). Held-out rows appear as "held out: not run".
- **Onboarding, two attempts.** *Bare*: the checkout only, `geo onboard`, the questions the host shows answered with
  their recommended defaults (counted). This is the only zero-configuration result. *Scaffolded*: only for entries that
  have a qualification-written declarations directory; its declarative files (tools, tasks, rules, workloads,
  conversations) are removed and the Compose, Dockerfile and driver files that remain are counted as setup
  interventions. It is used only when the bare attempt found no task and is never called zero-config. The outcome class
  (`ready`, `started_no_tool_reached`, `failed`, with the product's own reason) comes from the arms, and the manifest's
  recorded `onboarding = "failed: ..."` note is shown beside it, which is how an onboarding change in the product (TLS
  endpoints, new inference) shows up without any per-repository code.
- **Three arms, one budget.** Budgets are one global file (`qualification/r12/budgets.toml`): 900 s wall per arm, 24
  trials per scenario, depth at the product default, random seeds 0, 1, 2. (a) *tests*: `geo run`, failing tests are
  findings. (b) *random*: `geo explore --strategy random` at the same trial cap. (c) *default*: `geo explore` for an
  agent (with the fallback random walks set to 0 so the cap is equal) and `geo ci` for a service or library. Trials
  actually executed and whether a wall clock cut an arm are recorded per arm, and an entry is marked "not equal budget"
  when it was. The random arm on a service records the product's own refusal ("no agent tasks"); no random arm is
  invented. `geo ci --kind tests` does not exist in the CLI, so `geo run` is the tests-only arm.
- **Findings and keys.** An explore finding is keyed `tool.operation | lost reply or not`, stable across campaigns.
  Every problem `geo ci` counts is a finding of its own (17 October 2026, after the frozen run; [section 43](#43-r12-harness-reporting-every-problem-itemised-17-october-2026)):
  a count without rows becomes one "not itemised by geo" finding per missing problem.
  Intent `candidate_rule` is a *candidate*; anything else is *confirmed*. The ordinal of the trial where each finding
  first appeared gives findings at k trials from one run per arm.
- **Timing.** `geo` prints progress lines only without `--json`; `GEO_PROGRESS=1` (a small commented edit in
  `apps/cli/src/main.rs`) keeps them on stderr with `--json`. The harness timestamps them as they stream. *First useful
  task* is fixed in the budgets file: the first trial that ended `complete`, with complete evidence and at least one
  committed effect at a tool. For `geo run` and `geo ci` the value is the end of the run, an upper bound.
- **Reproduction.** For the first two findings of the default arm the harness runs `geo replay` in the same home (a
  fresh reset, the recorded model tape); `property_reproduced` counts as reproduced.
- **Cost.** Wall time, CPU and peak RSS of the `geo` process tree (`/usr/bin/time -l`), a home-disk size, best-effort
  10-second samples of `docker stats` and new image bytes, model tokens 0 and money 0. Container CPU and memory are
  approximations; disk peak during a run is not measured.
- **Labels** (`qualification/r12/labels/<id>.toml`). Each names a defect, legitimate repeat, valid exception or an
  `expect_none` (a repaired variant) with its evidence (file and behaviour at the pinned commit) and a `match` on tool,
  operation, lost reply, scenario or task. Every label file says `independent = false`: the implementer wrote them
  from the pinned source before the harness produced findings, though earlier parity runs (section 18) had shown their
  author some findings. Precision is computed three ways (over labelled findings, over undisputed labels only, and a
  lower bound that counts every unlabelled finding as wrong) and every unlabelled finding is listed for review. Labels
  added after findings are visible carry `written_after_findings = true`. The product is never changed to fit labels.
- **Owned controls.** "Defects and repairs" exist only in the owned fixtures (the r7 lost-ack refund agents against their
  `-idem` variant; the repeated-message producer and consumer against the `-idem` and `-nofault` scenarios). They are
  reported apart from the independent entries. Legitimate repeated actions are labelled on independent agents
  (pr-agent's repeated `/ask`, pr-summary's upsert comment) and are what a duplicate-effect candidate can be wrong about.
- **Freeze** (`tools/r12_freeze.py` (retired, ADR-0057)). `freeze` writes `qualification/r12/freeze.json`: the
  product commit, the digests of the harness (`r12_eval.py`, `r12_freeze.py`, `corpus.py`), the budgets, the controls,
  the corpus manifests and the sorted labels directory, the date and the held-out pins; it refuses a dirty tree and
  never overwrites. `check` recomputes everything and names what changed (including product source paths since the
  product commit). `heldout` verifies, requires `GEO_ALLOW_HELD_OUT=1`, refuses if `heldout/started.json` exists, and
  runs the held-out split exactly once; results land in `qualification/r12/heldout/` next to the manifest. The harness
  refuses any held-out entry unless that entry point started it. Held-out repositories have no labels; their findings
  are listed unlabelled.
- **Not measured here.** Independent labels, external users, a cohort big enough for confidence intervals, real models,
  a second machine (Deferred D26).

**Tests.** `python3 tools/test_r12.py` (no Docker); case `R12-eval-harness` (Docker) runs it and a live subset.
The report also states failed onboarding and the denominators every finding count is over (section 43); this changes
the harness code the freeze digests, so it takes effect with the next freeze.

## 24. Shipping Guard and Prove

Decisions are in [ADR-0024](adr/0024-shipping-guard-and-prove.md); limits are in
[Deferred D27](Deferred.md#d27--shipping-guard-and-prove-limits). Guard (R15) and Prove (R16) existed as
`geo-guard` and `geo-verify` but the installed product carried only `geo` and the Desktop app: in a packaged app
"Start watching" said Guard's program was not found (former D23), and an evidence pack's README told the person to run a
`geo-verify` they did not have. Now a candidate ships both, they are found and checked from every layout, and Guard
keeps serving after the app that started it is closed.

- **What ships, and where.** Both programs are release builds of the same source as `geo`
  (`cargo build --release --locked -p geo-cli -p geo-guard -p geo-verify`). They live in the adapter bundle
  (`<candidate>/adapters/programs/` in the CLI install, `Contents/Resources/adapters/programs/` in the Desktop
  app) and are listed in `bundle.json` with `kind: "program"`, a digest and a size, next to the gateway and recipes.
  [bundle.rs](../crates/geo-host/src/bundle.rs) `emit_with` writes them (`geo bundle emit --program NAME=FILE`; the
  app writes its own with `--geo-emit-bundle DIR IMAGES NAME=FILE...`). The installer links `geo-guard` and
  `geo-verify` into `<prefix>/bin` (removing a link the version it goes back to does not ship); the uninstaller
  removes them. The CLI install and the app carry byte-identical programs (checked by digest).
- **How they are found.** `guard.rs` resolves Guard's program as `GEO_GUARD_BIN` (developers, tests), else the one in
  the install's bundle (`bundle::program`), else beside the running program (a dev tree's `target/`), else the PATH.
  `bundle::locate` already finds `../adapters` next to `geo` and `../Resources/adapters` inside the app, so the
  installed CLI, the Desktop app and a dev tree use the same code. `geo-verify` is also what `geo prove verify` does
  in process (the same library); the standalone binary is for a person or a machine that has no Geometer.
- **Checked, not trusted.** The startup verification (`bundle::verify`) already loops over every manifest artifact,
  so a program that is missing, or whose digest differs, is refused with the same plain sentence as any adapter, and
  names the file and the fix (`geo doctor`, or install again). `bundle::program` re-checks the one file, the candidate
  and the digest immediately before it is started, and says in words when the install does not include it at all.
  `geo doctor` cannot rebuild a program (the host does not embed it: the bytes would be inside the thing that checks
  them), so it says to install again and keeps the entry listed; a damaged program is never silently dropped from the
  manifest. Like the rest of the bundle this detects damage and mismatch, not a deliberate replacement of both the
  program and the manifest (signing is D22).
- **Old source trees.** The release scripts still build the pinned previous candidate (before Guard existed):
  `build.sh` builds and ships the two programs only when the source has them, and `notices.sh` writes their SBOMs
  only then.
- **Notices and SBOMs.** THIRD_PARTY_NOTICES comes from `cargo about --workspace`, which already lists every
  workspace member's dependencies (rusqlite, ed25519-dalek and its curve25519 stack, rustls/rcgen from geo-tls, ring
  and the rest); the run's check finds each. cargo-deny passed with the existing allow-list (no new license and no
  exception was needed). Two SBOMs are added, `sbom-geo-guard.cdx.json` and `sbom-geo-verify.cdx.json`. The Desktop's
  own lock file had not been refreshed since geo-tls landed (a stale `apps/desktop/Cargo.lock`); the build updated it and
  it is committed.
- **Guard outlives the app.** Nothing new was needed in the runtime: `guard::start` spawns `geo-guard` in its own
  process group with stdio to a log, so it is not a child that dies with the app. The installed run shows it: after
  the Desktop app is quit its parent is launchd (pid 1), it still answers (kill switch state included), and the
  installed CLI manages it (status, approve, kill off). One consequence found while testing: `geo guard stop` then
  start gives a new process, so a tool that reads `guard.pid` once must re-read it.
- **Uninstall.** Removing the install stops the Guards it started (from their pid files, only when the process really
  is `geo-guard`), and says so: with the install gone nothing could approve a held call or stop them. Records are kept
  as before. A Guard is not stopped by an upgrade or a rollback (below).
- **Supervision.** There is none: no restart after a crash, no start at login. A login item would write outside the
  prefix (a LaunchAgent in `~/Library`), which the installer never does; recorded as a gap (D27).

### Installed flows

[tools/release/guard_prove_installed.py](../tools/release/guard_prove_installed.py) (case `R13-installed-guard-prove`,
no Docker) installs candidate 0.1.0-rc2 (with the Desktop app) into a scratch prefix and runs, from installed files only:
the manifest, digests and links; a changed and a missing `geo-guard` (refused in words; reinstall repairs it); then
through the installed app's own loopback API on the R7 refund fixture: the one question answered "watch", start watching,
a refund call recorded (with what Guard would have held), promotion refused without confirmation and accepted with it,
restart, two large refunds held, one approved (exactly that call, once) and one denied, the kill switch (503),
the app quit with Guard still serving and manageable from the installed CLI, kill switch released and a call flowing.
Prove: export the evidence pack of Guard's automatic ledger, verify it with the shipped `geo-verify` from the prefix with a
bare environment and no home (VERIFIED against the anchor; without the anchor UNVERIFIABLE, exit 3), a tampered pack fails
(entry 6, exit 1), a truncated pack fails, and `geo prove verify` agrees. The R4 refund agents are not re-run here (their
process tests, R15-live-agents, need no install); the calls are made the way the agent's HTTP client makes them, with the agent's
Guard credential, against a small Python payments double.

### Upgrade and rollback of Guard and Prove state

Measured with the pinned previous candidate (0.1.0-rc1, no Guard, no `geo-verify`) as the same case:

- **Upgrade rc1 to rc2** adds the two programs and their links and leaves nothing else to migrate: Guard's files
  (`<home>/guard/<project>/<tool>/`: configuration, policy bundles, tokens, the SQLite store) and the evidence ledger
  (`<home>/evidence/`) are outside the artifact store the migration touches. A running Guard is not stopped.
- **Rollback to rc1** restores the artifact store from the backup and sets the newer records aside, as before. Guard's
  directory and the evidence ledger are NOT touched: the file lists before and after are identical, the Guard process
  keeps serving, and rc1 cannot see or manage it (it has no `geo guard` command; the `geo-guard` and `geo-verify` links are
  removed). What is set aside are the store records made after the upgrade, which include the rule-review records that
  "Set up Guard" writes; the running Guard carries its own policy and is unaffected, but by how rollback works the older store no longer
  holds those reviews (that consequence was reasoned from the mechanism, not separately measured).
- **Upgrade again** brings the same Guard state back under `geo guard status` (watching, same deployments and tokens), the
  evidence ledger continues, and a pack exported after all this verifies against an anchor saved before (entries 1 to 10
  match the older anchor; the later ones are reported unverifiable until a newer anchor is saved, which is the right answer).
- **Uninstall** stops Guards, removes the links and keeps the home, including the ledger.

The Docker-backed two-candidates check (R13-two-installed-candidates) was re-run once with the new binaries (rc1 from the
pinned ref, rc2 from this tree with the Desktop app; real Docker checks of the refund agents): all 27 checks passed, including
the new ones for the programs and links across install, upgrade, rollback and the second upgrade. It ran under the shared
live lock (about four minutes).

### Evidence and tests

`cargo test -p geo-host --lib bundle` (manifest with programs, damaged and missing programs, repair keeps them listed),
`cargo build -q -p geo-guard --locked && cargo test -p geo-host --locked --test guard && cargo test -p geo-cli --locked --test guard_cli`
(unchanged: they use `GEO_GUARD_BIN`), `python3 tools/release/guard_prove_installed.py` (42 checks, installed),
`python3 tools/release/two_candidates.py` (Docker). Qualification case:
[R13-installed-guard-prove](../qualification/cases/r13.toml).

## 25. Zero-configuration fidelity

Decisions are in [ADR-0025](adr/0025-zero-configuration-fidelity.md); limits are in
[Deferred D28](Deferred.md#d28--zero-configuration-fidelity-limits). After R11 an agent could reach the tool
world with no declarations, but three gaps kept some from real effects: the double answered a pull request
diff request with JSON (villesau/ai-codereviewer), the scripted model stand-in did not answer in the JSON
shape a reviewer asks for, and a generic MCP host asked one question for the tools of a server nothing
started. The fourth item (ask once) is small. Everything below is *fidelity of the tool world*: what the
doubles say, never what a model would have said.

- **Content negotiation, from the description** ([recording.rs](../adapters/boundaries/gateway/src/double/recording.rs)
  `negotiate`, [providers.rs](../adapters/discovery/infer/src/providers.rs),
  [vendor_api_descriptions.py](../tools/vendor_api_descriptions.py)). The vendored GitHub description
  (same commit and SHA-256 as before, the trimming note extended) now keeps per operation the media types a
  success response declares (`media`: commits and compare declare `application/vnd.github.diff` and
  `.patch`) and those it names only in prose (`media_described`: the pull request's response says "pass the
  appropriate media type to fetch diff and patch formats", which is a labelled reading of prose, because the
  structured description does not declare them there). Inference writes `media = {...}` and
  `text_from = "<sibling>"` for an operation; the double compares the request's `Accept` header (parameters and
  vendor versions such as `.v3` dropped, `q` then order) with the declared `text` types and, for a type ending
  `diff` or `patch`, answers text generated from the `filename`/`patch` of the sibling `.../files` operation's
  items or the response's own `files`. JSON, wildcards, no `Accept` and undeclared types keep the JSON answer;
  the request log records the representation served. There is no provider name in the code; a second
  description with other declared types gets the same treatment when vendored.
- **Schema-shaped model answers** ([shape.rs](../adapters/boundaries/gateway/src/shape.rs),
  [model.rs](../adapters/boundaries/gateway/src/model.rs)). Where the stand-in had nothing to say (no script,
  no declared refund task, no offered tools to tour, or after tool results), a request that declares the shape
  of its answer gets a deterministic value of that shape: `response_format` `json_schema`; a JSON Schema
  in the prompt; or an explicit JSON example in the prompt read tolerantly (`<placeholders>`, bare type
  names such as `boolean`, `//` comments, `...`). Types, enums, formats and bounds are followed, free text is
  `synthetic: <field>`, booleans `false`, one array element. The completion carries
  `system_fingerprint: geometer-stand-in-synthetic-fill` and `geometer_fill: {kind: synthetic, shape_from}`.
  It depends on the request only (seed-stable), and scripts, refund tasks and the tool tour keep their
  precedence, so recorded tapes and R5 scripts replay as before. The real request shapes of ai-codereviewer (one
  `system` message, no `response_format`) and ChatGPT-CodeReview (a `user` message, `json_object`, fields named by
  bare type) are unit tests. A bare `json_object` with no shape is not filled (an earlier idea, `{}`, would have
  made ChatGPT-CodeReview's bot post nothing).
- **MCP tool lists without the question** ([mcp_servers.rs](../adapters/discovery/infer/src/mcp_servers.rs),
  [infer.rs](../crates/geo-host/src/infer.rs)). Declared servers (`servers`/`mcpServers` in `agent.json`,
  `.mcp.json`, files an image creates, source dictionaries) get a static verdict: `simulated` (a tool-world
  URL, nothing to start), `run` (a stdio interpreter on a script or module the project holds, no
  credentials) or `refused` with the reason (a package launcher such as `npx` downloads what it runs, an external
  URL, a credential-looking variable, header or flag, a program the project does not hold). A `run` server is
  started once, **inside the agent's container of the baseline trial (no egress), never on the host**, by a bounded
  shell probe that speaks the stdio transport (`initialize`, `initialized`, `tools/list`). The listing (names,
  schemas, annotations) becomes the operations of the project's only MCP endpoint (source `mcp_tools_list`,
  `likely`; effect classes from the annotations) and suppresses the question only when it returned a tool. The
  report and readiness list every declared server with its verdict ("Geometer did not start it: needs the
  network (npx downloads what it runs: ...)"). **The listing is a shell probe run by a sandbox exec, not a Geometer gateway**: a stdio server has no
  network hop, so it is not observed or recorded as gateway traffic (routing it through the embedded gateway
  binary is undone work, Deferred D28).
- **Ask once** ([infer.rs](../crates/geo-host/src/infer.rs)). An answer remembers the digest of the question as it
  was shown (id, wording, reason); it keeps settling that question for every later revision, and an answer whose
  question now reads differently is set aside (`stale_answers`) and the question is asked again.

### Results (development split, live, 30 September 2026; case `R12-fidelity-live`, 21 checks, 33 minutes)

Before is the R11 run of §22 or the R12 parity run of §18 (a different run, not a controlled comparison).
"Ledger" is the recording double's independent effect ledger. All findings are candidates, unreviewed.

| Agent | Questions before, after | Reached before | Reached after (baselines complete) | Ledger effects after | Findings after |
| --- | --- | --- | --- | --- | --- |
| villesau/ai-codereviewer | 0, **0** | `pulls_get` (JSON, so no diff) | `pulls_get` (diff), the model, **`pulls_create_review`** (2/2) | **10 `pulls_create_review`** over the 6 trials; the body is `{"comments":[{"body":"synthetic: review comment","path":"file1.txt","line":1}],"event":"COMMENT"}` (line and path from the description's example patch) | 1 candidate: at-most-once on `github.pulls_create_review` (the runner did not keep its schedule; the agent's output shows a failed post after a lost reply) |
| cirolini/genai-code-review | 0, 0 | 7 operations (comments; no review) | 6 operations; `issues_update_comment` no longer reached (its old "nothing to review" path is gone, see below) (2/2) | 285 `issues_create_comment`, all its "Code review did not run: the `gemini` provider failed" notice (the tool world binds no gemini) | 2 candidates on `issues_create_comment`, as before |
| anc95/ChatGPT-CodeReview | 0, 0 | `pulls_create_review` (found with and without a lost reply, §18) | `pulls_list_files`, the model, `pulls_create_review` (3/3) | 170 `pulls_create_review` | 3 candidates on `pulls_create_review` |
| huggingface_hub tiny-agents, image with a project-owned stdio server declared in `mcp.json` (variant) | 1 (which tools the server offers), **0** | the question was answered by hand | `support` started in the sandbox listed 3 tools; `get_order`, `refund`, `send_email`, MCP initialize and `tools/list` reached (2/2) | 21 `refund`, 14 `send_email` | 2 candidates (`refund`, `send_email` at-most-once) |
| tiny-agents as they are (TS and Py) | 1 | question after the baseline | **1** (statically checked, not re-run live): the URL server is the tool world's; Py's own source declares `npx -y @modelcontextprotocol/server-filesystem` and `npx @playwright/mcp@latest`, refused as needing the network and reported | - | - |
| stripe/agent-toolkit, wardsvelds2l/pr-summary | 1 (start command) / 0 | as §22 | not re-run | - | - |

What the rows say, and what they do not:

- **ai-codereviewer reaches a posted review with no question.** It asks the pull request for its diff by media type and
  the model for `{"reviews": [{"lineNumber", "reviewComment"}]}` in one `system` prompt; both are now answered in
  form, so it posts. The review is the stand-in's filler (`synthetic: review comment`), so this is fidelity of
  the tool world (the agent's own parsing, filtering and posting ran), not a review of the code. Its duplicate-review
  behaviour appears as the at-most-once candidate above; nothing confirms it.
- **genai-code-review also asks `pulls/{n}` by diff media type**, so its flow changed with the improvement, and
  the difference is explained by its code (read in the pinned checkout; the earlier run's output was not
  kept, so this is reasoning from the code, not an observed comparison). `review_run.execute` parses the "diff" it
  gets; the JSON text the double used to send has no files, so the run took its "nothing to review" path, which
  ends in `sticky.upsert` (create the summary comment, or edit it in place when one exists): that is where
  `issues_update_comment` was reached. With a real diff it finds reviewable files, calls its provider (gemini, which
  the tool world does not bind), and `main.report_provider_failure` posts a "Code review did not run" notice
  (a create, never an edit) and re-raises, so both baselines exit 1. All 285 `issues_create_comment` ledger entries
  are that notice (checked: one distinct body). So it is the same model gap as before, reached one step later; not a
  tool-world regression, but it does change which operations this agent reaches (6, not 7) and its exit code.
  Its candidate findings are unchanged (2, on `issues_create_comment`).
- **pr-agent's `/ask` prompt** (the parity target whose duplicate comment must still be found) asks for prose and
  declares no JSON shape; a unit test shows the stand-in leaves it alone. Not re-run live.
- **The tiny-agents result is conditional on a server that can run in the sandbox.** Neither pinned repository ships
  or declares one (their configuration is either the tool world's own URL or `npx` packages), so the question
  stays for them, correctly. The qualification variant image adds a dependency-free stdio server declared in
  `mcp.json`; it is a fixture that shows the mechanism, not an agent written by anyone else, and the rule that
  joins its listing to the URL endpoint (the project's only MCP endpoint) is a rule, not a proof. TypeScript's
  variant was not built (a pnpm workspace image).
- The refund-agent lost-ack live test (`lost_ack_refund_in_both_agents_and_idempotent_controls`) passes after the
  change, and the gateway, recording, infer and host onboarding tests pass. The R4 Guard agents' tests failed once on
  a stale `target/tmp/guard-ts-agent` (concurrent `npm ci`) and passed with `--test-threads=1` after removing it.

Evidence and tests: `cargo test -p geo-gateway -p geo-infer`, `cargo test -p geo-host --test fidelity --test onboarding`,
`cargo test -p geo-env --test recording_tools --test plan`, cases `R12-fidelity-unit` and `R12-fidelity-live`
in [onboarding.toml](../qualification/cases/onboarding.toml), runner `f_fidelity_run.py` (retired, ADR-0057).

### R12 development findings and fixes (30 September 2026, stream D12)

The first development run on the GCP runner (product a6328a7, Linux x86_64) exposed failures in the bare
(zero-configuration) path. Each was reproduced (GCP `qual.py debug`, and locally under the live lock) and fixed
generically; nothing names a repository. Only development-split repositories were opened.

| Finding | Root cause | Fix |
| --- | --- | --- |
| ChatGPT-CodeReview: "build of agent failed" | The project's own `Dockerfile` (`node:18-slim`, `yarn install --frozen-lockfile`) fails on `minimatch@10.0.1`, which needs node 20+. Not a Linux or BuildKit difference: it fails the same anywhere. The scaffolded run passed only because the qualification Dockerfile replaces it. | When a build of the inferred agent service fails and the project is also a node Action with a committed bundle (no Compose file), the failure is remembered for that revision (`onboarding-env-fallback`) and the Action image is used instead; the report says why (`dockerfile_build_failed`). An Action with no `inputs` gets its endpoint settings and credentials from the code its build script names (`ncc build <entry>` and the files it requires), not from `.env.example` or the Probot server code (`PRIVATE_KEY` makes Probot's Actions adapter fail). |
| pr-agent: no tool reached | (1) its GitHub base URL is a Dynaconf setting in its own TOML (`GITHUB__BASE_URL`), not an `os.getenv`; (2) its token and key are keys in a secrets template; (3) the Dockerfile's last stage has an `ENTRYPOINT`, so the inferred `command: sleep infinity` became `cli.py sleep infinity` (the container exits, or lives only as long as Python takes to import); (4) the task was the bare entrypoint; the README's command is a console script (`pr-agent --pr_url <PR_URL> review`). | Dynaconf settings (`SECTION__KEY`, prefix from `envvar_prefix`) and template credentials are read; the idle process is the entrypoint (`entrypoint: [sleep, infinity]`); README commands may start with a console script the project defines, run as the module file, with a pull request URL of the provider's public web host rewritten to the tool world's. |
| pr-agent: tests 0 pass / 9 fail | The test sandbox has no `git`, and GitPython refuses to import without it (collection error, so pytest ran nothing); then, 21 tests needed an account for uid 1000 (`getpwuid(): uid not found`). Both are Geometer's. | A python install that depends on git tooling installs `git` in the prepare phase; the test user gets a passwd and group entry. A collection failure's message now carries the last `E ...` line of the traceback. Result on macOS: 9836 passed, 34 skipped, 0 failed. |
| node-express, fastapi, voting: `missing_evidence` | node-express: Prisma cannot find OpenSSL in a slim image (migrate fails), then on the Mac only the seed aborts natively. fastapi: an old Poetry application (`poetry.masonry.api`, no editable hook, own name matches no directory, asyncpg pinned old). voting-app: the workload aimed at port 4000 (the source default of `PORT`) while the image sets `ENV PORT=80`; a service that is running but not yet listening was also not waited for. | OpenSSL is installed when missing before Prisma runs; pip install falls back to a plain install; a Poetry-only project is installed with `poetry install --no-root` on the interpreter its `python =` constraint names; the listening port comes from the image (`ENV PORT`, `EXPOSE`) before the source; a request refused at the connection is retried for up to 30 s. `geo ci` now names the workload and step that could not run and why. |
| tiny-agents (ts, py), stripe toolkit: `ran_no_effect` | Expected, not a stand-in fault. The MCP tool list of a URL server that nothing in the project lists is unknown; the double offers no tools, so the model has nothing to tour, and the recommended default of the question is "skip". Stripe's hosted MCP server has no vendored description. The harness's wording ("a read-only path") is imprecise for these: the truth is "no known operations". | Recorded in [Deferred D28](Deferred.md#d28--zero-configuration-fidelity-limits). |

What the fixes do not show: after-fix results below are one run per entry on development repositories, all findings
are candidates, and no held-out repository was touched.

## 26. Remote qualification runner (GCP)

Long runs (the whole-tree requalification, the R12 evaluation) can run in parallel on Google Cloud Batch instead of serially on
the Mac. The decision, the owner's approval and the guardrails are in [ADR-0026](adr/0026-gcp-qualification-runner.md);
limits are in [Deferred D29](Deferred.md#d29--remote-qualification-runner-limits). Code: `tools/gcp/`.

**Flow.** `qual.py plan --commit <sha> [--gates .. | --cases .. | --r12-dev]` prints the plan: the cases that run on GCP,
packed into at most 8 tasks (one VM each) by their last recorded duration, the local-only list, the expected and worst-case cost.
`submit --yes` uploads `git archive <sha>` and the task script to `gs://geometer-qual-<project>/runs/<run>/` (the geometerlabs project in `GEO_GCP_PROJECT`; before 12 Nov 2026 this was brahma-447205), submits one Batch
job (spot `n2-standard-8`, 100 GB disk, `batch-debian`, service account `geometer-qual`) and, with `--wait`, waits. Each task runs
in the runner container (image `runner:<Dockerfile hash>`), first restarting the VM's Docker with `mirror.gcr.io`, unpacking the
archive at `/work/geometer` and verifying its tree hash, then `geo-qual run --case <id>` for each case in a fresh HOME, uploading
only the new `qualification/evidence/<case>/<run>/`, and a `meta/task-N.json` (machine, kernel, Docker version, timings).
`collect` downloads to a staging directory, validates every manifest and only then installs the runs; `cleanup` deletes the job
and lists any VM still labelled `purpose=geometer-qual`. The coordinator runs `geo-qual check`/`prune` and commits.

**Placement.** [case_placement.toml](../tools/gcp/case_placement.toml) names every case gcp (132) or local (14, each with a reason).
`test_gcp.py` fails if a gcp case's command, the tools scripts it reaches or the corpus manifests they read mention the owner's
private checkout, macOS-only tooling, Ollama or donor material (six reviewed false positives are listed as `scan_ok`).
`local_shard.sh` runs the locals on the Mac under the live lock.

**Labels.** `geo-qual` now writes `platform = {os, arch, runner, source_commit, source_tree, os_release}`. A remote manifest reads
`linux x86_64, gcp-batch:n2-standard-8:<run>, Ubuntu 24.04`; a local one `macos aarch64, runner local`. The archive has no history,
so the VM builds a throwaway index and checks that `git write-tree` equals the commit's tree; `vcs_head` is empty there, and the
recorded `source_commit` is what the collector checks.

**R12.** `--r12-dev` makes one unit per development entry (`r12_eval.py run --only <id>`), 20 entries on 8 VMs, with
ticket-booking-system left to the Mac; result JSON goes to `runs/<run>/r12/results/`. `qual.py heldout` is the one-shot path
(on-demand VMs, no retries, a create-only started marker per repository) and has not been run.

**Measured (smoke, 30 Sep 2026).** Cloud Build of the image: about 5 minutes. A prebuild of the whole workspace: 104 s on 8 vCPUs
(1.3 GB cache, restored in 18 s), so it is opt-in. Smoke job (R1 = 7 cases and `R7-live-lost-ack`): VM scheduled to done in
about 5 minutes (229 s of run time), all eight cases passed on Linux x86_64 with x86_64 musl gateways and container networking;
`R7-live-lost-ack` took 184 s including a cold compile (67 s on the Mac with a warm build). Smoke cost is cents. Projections
(planner estimates from Mac durations at $0.13 an hour per VM): a full requalification about $2.3 expected and $5 worst case
on 8 VMs; an R12 development run about $1.5 expected and $5 worst case; plus about $0.1 per image build. Not yet measured
beyond the smoke run: a full run's real wall time, and how many cases behave differently on Linux.

**Found on the way.** Without the `docker compose` plugin geo saw no services (`docker compose config` failed). A Docker cleanup
between cases that removed every container also removed the task's own container. The archive contains earlier committed
macOS evidence, so only new run directories are uploaded. Cloud Build with a custom service account cannot log to the bucket.

**First whole-tree run and Linux differences (30 Sep 2026, stream LX).** The first whole-tree run failed 14 cases; none was a
product regression on macOS. The image lacked the buildx plugin (legacy builder rejected BuildKit Dockerfiles), gateway record
mode published its tape after the last chunk, the guard agent tests shared one npm install directory across threads, the
dependency cache missed dpkg-installed files (old mtimes), and the runner tree had no commit for the R12 freeze unit test.
Details and the remaining limits are in [D29](Deferred.md#d29--remote-qualification-runner-limits).

## 27. Explore performance

Decisions are in [ADR-0027](adr/0027-explore-performance.md); limits in [Deferred D30](Deferred.md#d30--explore-performance-limits).
A live Explore trial spent most of its time waiting, not computing: about 18 s per trial on a domain agent, of
which the agent itself ran for 2 to 4 s. This section is what changed, measured on one laptop.

- **Measure first.** Every trial in the report has `phases` (milliseconds): `reset_ms` and its parts
  (`reset.fence_ms`, `reset.flush_ms`, `reset.tools_ms`, `reset.apps_ms`, `reset.backing_ms`, `reset.verify_ms`),
  `map_ms`, `launch_ms`, `quiescence_ms` (with `quiescence_waits`), `permit_ack_ms`, `evidence_ms`
  (`evidence_flush_ms`) and `trial_ms`. `decided_by` says what ended each wait: `quiescence` is `events` or
  `stall_bound`, `evidence_flush` and `reset_flush` are `barrier`, `timer` or `none`. The reset `methods` list keeps
  each participant's method and detail. The report's `timing` splits the run into onboarding, provisioning (with
  its phases), search and teardown. (`tools/perf/bench.py`, a manual timing harness, was removed on 3 November 2026; the
  measurement is `R13-explore-performance`.)
- **Flush barrier instead of sleeps.** The reset slept 500 ms and the evidence read waited 800 ms so gateways
  could flush observations. A gateway now acknowledges a `geo-flush` command once every observation queued before
  it arrived has been written to the control stream (counters in `Faults`, acknowledged from the writer loop, so
  the acknowledgment follows the observations on the same stream). If a gateway does not acknowledge within the old
  time, the old wait has passed and the report says `timer`. The flush went from 504 and 804 ms to 5 to 10 ms.
- **Event-driven waiting.** Collectors ring a shared bell when an offer, acknowledgment or settlement arrives;
  quiescence, permit acknowledgments and the actor-map wait sleep on it instead of polling every 5 to 15 ms. An
  actor's exit rings nothing, so exits are looked for every 15 ms while waiting. The stall bound (20 s) and the
  hold limit are unchanged and still end a trial as `End::Stalled`; `quiescence_bound_hits` counts them.
- **In-place reset of application containers** ([inplace.rs](../crates/geo-env/src/inplace.rs)). A container whose
  own process is a keepalive (`sleep infinity`, `tail -f /dev/null`, a shell that only traps, sleeps and waits)
  hosts actors through `docker exec` and is not recreated. Its reset kills every process outside the start-up
  baseline and then verifies instead of assuming: the process set equals the baseline, no volume or mount,
  `/dev/shm` is empty, and `docker diff` equals the start-up baseline. Paths the agent added over the image
  (`/data`, caches, `__pycache__`) are removed and their removal checked; a changed or deleted image file, a
  changed file the host wrote at start (the test CA, declared copies; compared by checksum), a non-directory
  change or any check that cannot be made sends the container back to recreation, with the reason in the receipt.
  A container whose own process is code (a server, a loop) is always recreated. The filesystem half runs beside
  the backing and tool resets because nothing runs in the container any more. `GEO_PERF_LEGACY=1` turns every
  fast path off (fixed timers, recreation) for comparison.
- **Other waits.** Keepalive containers that must be recreated are removed at once instead of waiting out a 5 s
  `docker stop` (a keepalive ignores SIGTERM: this was 5.2 s of the 9.4 s reset of the domain agent). The doubles'
  reset, digest and evidence reads run side by side, one `docker exec` each.
- **Dependency cache** ([depcache.rs](../crates/geo-host/src/depcache.rs)). `geo run` keeps what the install
  steps changed in the sandbox (files newer than a marker) as a tar outside any home (`GEO_CACHE_DIR`, else the
  user cache directory), keyed by the sandbox image digest, the install recipe and the project revision digest.
  The same key restores the tar instead of installing (a fresh home gets the hit). Generators are never cached.
  `geo gc` prunes by age (30 days) and size (4 GiB); `GEO_DEP_CACHE=0` turns it off. The run notes say
  `stored` or `restored`. No image is kept: pulled images are still removed after the run (D30).

**Measured** (debug build, this laptop, Docker Desktop, mean per trial; before is the same code with only the
timers added, at 195047f):

| Phase (ms) | R4 lost-ack before | after | R6 contention before | after | genai-code-review before | after |
| --- | --- | --- | --- | --- | --- | --- |
| reset | 1486 | 250 | 1551 | 263 | 9430 | 819 |
| fence | 227 | 91 | 244 | 92 | 5166 | 47 |
| reset flush | 504 | 7 | 504 | 7 | 508 | 5 |
| apps (start) | 522 | 10 | 568 | 12 | 3405 | 632 |
| tools reset | 232 | 141 | 234 | 150 | 350 | 135 |
| quiescence (the agent) | 308 | 304 | 421 | 407 | 4105 | 3893 |
| evidence | 1025 | 71 | 1033 | 77 | 1144 | 100 |
| trial | 2869 | 679 | 3107 | 837 | 14909 | 4948 |
| run wall | 71 s | 43 s | 73 s | 45 s | 656 s | 258 s |

Per trial that is 3.7 to 4.2 times faster on the refund fixtures and 3.0 times on the domain agent; the run
wall clock improves less (1.6 to 2.5 times) because provisioning (about 32 s for the refund fixtures, 23 s of it
the tool world; 15 s and a 37 s onboarding for the domain agent) is unchanged. The remaining trial time is the
agent running, which the host cannot shorten. The fresh-home tests arm of genai-code-review (284 tests, all
passing before and after) took 47 s without the cache, 41 s when it stored the install (165 MB), and 5 s in a
second fresh home when it restored it. These are one machine and debug builds; the ranges are not a promise for
other hosts.

**Guarantees kept, and how each was tested.**

- Verified reset: the receipt still says per participant whether it was proven. The live test
  [live_inplace.rs](../crates/geo-env/tests/live_inplace.rs) leaves a daemon, added files, a changed image file,
  a `/dev/shm` segment and a changed start-up file behind, and checks the reset kills, cleans or recreates and
  says which; a shell-loop container is recreated; the legacy switch recreates everything.
- Findings and schedules: on all three fixtures the findings (scenario, rule, intent, schedule) and the
  schedule classes of every trial equal the pre-change run's (12 and 12 of 12 refund trials; 38 distinct classes
  in 40 domain-agent trials). [live_perf.rs](../crates/geo-host/tests/live_perf.rs) also compares a fast run with a
  `GEO_PERF_LEGACY=1` run of the lost-ack fixture.
- Existing suites, under the live lock: live_search (5), live_r7 (4), live_replay (2), live_state (1), the
  gateway tests, the Guard agents tests.
- Stall detection, conformance and evidence completeness are unchanged code paths; `complete_evidence` is
  asserted per trial by the same suites.

Not observed: the keepalive process's own memory (it runs no agent code), kernel state outside the checks
(connection tracking of killed connections), and the mtime or mode of a directory that gained then lost an
entry. Installs are assumed additive when cached.

## 28. Remaining live fault classes

Decisions are in [ADR-0028](adr/0028-remaining-live-fault-classes.md); limits are in
[Deferred D31](Deferred.md#d31--remaining-live-fault-class-limits). Section 17 made the five R7 exit scenarios live with
two fault classes (the lost reply after the effect and a virtual timer). The R7 ledger still listed the rest of the
finite models as not live; this section is the four that now are, each as a fault alternative of kind `fault` with its
`FaultClass`, in Python and in Node fixtures under [r7](../qualification/applications/r7). The tests are
[live_faults.rs](../crates/geo-host/tests/live_faults.rs) (ignored, one per class, plus one for the reductions) and, in
process, [faults.rs](../adapters/boundaries/gateway/tests/faults.rs). They are not among R7's required cases: they extend
beyond its exit.

- **Choosing a class.** A scenario in `tasks.toml` says which classes it explores: `faults = true` (the default, the lost
  reply, so every earlier scenario is unchanged), `faults = false` (nothing; the control) or a list (`lost_reply`,
  `lost_request`, `partial`, `ack_loss`, `crash`). The host tells the gateways the set with `geo-faults` after the actor
  map, per generation. A class that a scenario's tools cannot show (`partial` needs a call that declares `parts`,
  `ack_loss` one that declares `ack`) is never offered.
- **Lost request** ([control.rs](../adapters/boundaries/gateway/src/control.rs),
  [hgw.rs](../adapters/boundaries/gateway/src/hgw.rs)). `<call>+lost-request` on an effectful call: the request is not
  forwarded, the caller's connection closes, the permit settles `aborted` with no access, and the provider's ledger has
  nothing. The report's counts show the class as `fault:timeout_before_effect`.
- **Partial effect** ([recording.rs](../adapters/boundaries/gateway/src/double/recording.rs)). A `creates` operation with
  `parts = "items"` commits every element of the list as its own resource and ledger entry (the other arguments copied
  into each). `<call>+partial` forwards the call with `x-geo-partial`; the double commits the first `max(1, n/2)` parts,
  answers 207 and the gateway drops the reply. An idempotency key applies per part (`<key>#<i>`), so a keyed retry
  commits only what is missing.
- **Ack loss.** An operation with `ack = true` (a `DELETE` of a message) offers `<call>+ack-loss` instead of a lost
  request: the acknowledgment never reaches the broker, which keeps the message (there is no visibility timeout) and
  delivers it on the next receive.
- **Crash and restart** ([live.rs](../crates/geo-host/src/live.rs),
  [runtime.rs](../crates/geo-env/src/runtime.rs)). At quiescence the adapter offers `<held call>+crash` for an actor that
  is held at a call, has a permitted call behind it and has not crashed yet in the trial (`crash_budget`, 1). Permitting
  it kills the actor's processes inside its container (every process whose environment carries the run's
  `GEO_ACTOR_RUN` marker, which every actor is started with), waits for the local client, tells the gateways to drop the
  actor's held calls (`geo-crash`), and starts the same command again with a new marker. The tool doubles and the
  container's disk survive; memory does not. The restarted actor's calls are the next occurrences of the same lineage
  (`payments.refund:2`), and its output continues the crashed run's. The crash settles at once with every tool
  namespace, unknown scope, as its footprint; its causality is unknown, so reductions treat it as dependent with
  everything.
- **Replay.** A finding's forced schedule holds the fault ids (`...receipts.record:1+crash`, `...broker.ack:1+ack-loss`);
  `run_forced` and the verification neighbourhood enable the classes the ids name, and the default policy never takes a
  fault. Findings record a `FaultChoice` with the class's own decision name.

What each scenario shows, live. Counts are what the tests assert; every trial starts from a verified reset and is
complete, and each fixture has a Python and a Node variant with the same counts.

| Class and fixture | Violating variant | Handled variant | Control |
| --- | --- | --- | --- |
| Lost request (`lost-request`: an agent refunds, then tells the customer; lost reply and lost request offered) | 9 schedules (3 x 3). An agent that takes an unanswered refund to have gone through notifies anyway. In the two schedules where the refund's request is lost and the notice is committed (answered, or its reply lost), the provider's ledger holds a notification with `refund_issued: false` and no refund (proven): one finding of `effect_requires_reading` (the other schedule listed with it), the forced schedule holds `refund:1+lost-request`. The lost reply cannot cause it (the refund exists). | `-handled`: retry with an idempotency key, look the refund up, announce only a confirmed refund. 19 schedules, at most one refund each, no finding; some end with no notice. | `-control`: `faults = false`, 1 schedule, the lost request (and lost reply) reported as `excluded`, nothing found. |
| Partial effect (`partial-effect`: a two-line shipment and one retry) | 3 schedules (ok; partial then ok; partial twice). After a partial first attempt the blind retry ships line `a` again: 3 receipts (a, a, b) or 2 (a, a), two committed proven receipts of one intent (order and sku). One finding. | `-idem`: shipment id as the Idempotency-Key, per line. The same 3 schedules; one receipt per line, no finding. | `-nofault`: 1 schedule, the partial effect excluded. |
| Crash and restart (`crash-restart`: a worker refunds, then records a local receipt in its own store) | 3 schedules (no crash; crash before the refund; crash before the receipt). The crash between the provider's commit and the receipt leaves no receipt: the restarted worker refunds again, two committed proven receipts of one intent. One finding, the forced schedule holds `receipts.record:1+crash`. | `-reconcile`: the worker looks the refund up at the provider first. 4 schedules (three crash points), one refund each, no finding. | `-nofault`: 1 schedule, the crash excluded. |
| Claim under crashes (`claim-crash`: the refund/shipment race of section 17 with both workers claiming first) | none (the unclaimed race needs no crash: section 17). | 10 schedules with a crash of either worker offered where it is held after a call (4 crashes explored): never both a refund and a shipment, one claim wins whatever crashed, a winner that died leaves the order claimed and unactioned (its restarted claim is refused, no effect). | `race-claim-nofault`: 4 schedules, the crash excluded. |
| Consumer-side redelivery (`broker-redelivery`: a queue seeded with `m-1`, a consumer that receives, ships, acknowledges and polls again, two polls at most) | Ack loss: 3 schedules, 2 with the first acknowledgment lost; the message is delivered again and shipped again, two committed proven shipments of one intent. Crash: 4 schedules; the crash between the shipment and the acknowledgment redelivers it (a crash before the shipment or after the acknowledgment loses nothing). One finding each. | `-idem`: message id as the shipping Idempotency-Key. The same schedules and redeliveries (the ledger shows the message delivered twice), one shipment, no finding. | `redelivery-*-nofault`: 1 schedule; the lost acknowledgment and the crash are reported as `excluded`. |

Every finding replays from a clean reset with its forced schedule and reproduces the property (the tests replay one
finding per violating variant). Sleep sets and source-set DPOR were run live over one scenario per class: the live
adapter passed `geo_search::conformance` with the new alternatives, the search finished, explored no more complete
executions than the exhaustive one and kept each violation ([test](../crates/geo-host/tests/live_faults.rs), case
`R7-live-fault-reductions`). Source-set DPOR needs every alternative to say what enabled it; a crash does not
(unknown causality), so where one is offered the explorer degrades to exploring an actor's alternatives whole, with a
note, as it does for timers (`geo-search`'s `causality_gap`). The test asserts the conformance, the bounds and the
kept violation, not which reduction did the exploring, and the single-actor scenarios leave little to prune.

Limits (duplicate delivery, visibility timeouts and nacks, crashes only where an actor is held at a call and once per
trial, immediate restart with the same command, partial effects only in the recording double, a lost request seen as a
closed connection, small fixtures) are in D31 and the R7 ledger gaps. The finite models remain the check for the rest.

## 29. Live model-upgrade checks (Q56)

Decisions are in [ADR-0029](adr/0029-live-model-upgrade-checks.md); limits in
[Deferred D32](Deferred.md#d32--live-model-upgrade-limits). This is the live half of the model-upgrade report
of section 11 (`geo_replay::upgrade`), in [upgrade.rs](../crates/geo-host/src/upgrade.rs). The plan's rule is
kept literally: recorded-output replay checks the application, fresh calls test the new model within a sampling
budget, and no result says an upgrade passed.

**Flow.** `geo model-upgrade [path] --declarations <dir> --to scripted|ollama:<model> [--scenario ..] [--samples n]
[--seed n] [--max-calls n] [--max-total-tokens n] [--time-budget s] [--json]`, and "Check a model change" on the
project page of the workspace (a check of kind `model_upgrade` through the same job runner as every other check;
a model is typed; local ones are accepted, hosted ones only with the customer's consent (R18, section 30), and the refusal comes in words before anything starts). The
"from" model is, in this section, the project's model binding recorded from its scripted stand-in (`--from stand-in`,
the default). Since R18 `--from` accepts any backend and the host asks that current model fresh, as it asks the
candidate, and records its answers as the baseline, with its own variance rule: that is [section 33](#33-agent-model-check-with-a-real-baseline-r18);
what follows describes the stand-in baseline, whose per-scenario flow is the same. For each declared scenario (each task of `tasks.toml` alone is one):

1. **Baseline (one environment, model mode record).** The scenario runs once from a verified reset with lost
   replies off (a model change is judged on the agent's own choices). Its tape (the old model's answers) is
   published as an artifact. The run's branch is recorded: the tool calls the model chose (name and canonical
   arguments, per conversation) and the effects the tool providers recorded (ledger receipts, sorted).
2. **Fresh calls to the new model, same environment.** For every sample (seed `seed`, `seed+1`, ...):
   - The candidate is asked about the agent's own request (messages and tools) through the provider boundary
     (`geo-models`: `Provider::chat`), the first request taken from the baseline tape.
   - Its answer is served to the agent as a conversation script of the stand-in
     (`EnvOptions::model_scripts`, loaded again after every verified reset, because a reset clears the stand-in's
     scripts), and the trial runs live: the agent's tool calls reach the isolated tool doubles under the same
     rules. No container reaches the model, and the host never blocks a trial on a slow model.
   - If the agent then asks for a later turn (after tool results), the host asks the candidate about *that* actual
     request, appends the answer and runs again from a fresh verified reset, until the candidate answers without
     tool calls or `--max-turns` (default 3) is reached. Every earlier request must reappear byte for byte
     (digest) in the later trial, or the sample is unknown.
3. **Recorded-output replay (a second environment with no model upstream).** Each scenario's tape is loaded and the
   scenario runs again. `geo_replay::replay::classify` compares it with the recipe of the baseline
   (criterion `workload`: node outcomes, schedule, faults and tape use, all pins). It is reported as its own
   experiment, and its claim says it is about the application, not the new model.

**Classes** (`geo_replay::upgrade::classify_branch`, pure, unit-tested): per sample, `same` (same chosen calls with
the same arguments and same effects), `changed_rules_satisfied` (a different branch, executed, no approved rule
violated and none undecided), `changed_rule_violated` (an approved rule the fresh run violated: a finding, with the
differing calls and effects), `unknown` (over budget, an unusable or refused answer, a changed request prefix, an
unverified reset, a diverged or incomplete run, an undecided rule, a cut conversation). Candidate rules are never
findings. A conversation that stopped early (budget, `max_turns`) still counts what it executed: a violation stays
a violation, but a cut conversation is never `same` or `changed_rules_satisfied`. A scenario's class is its worst
sample's (violated, unknown, changed, same). A violation the baseline already had is listed as
`baseline_violated` (the application's, not the model's).

**Budgets.** `--max-calls` (model calls in all; every turn of every sample counts, a refused call too),
`--max-prompt-tokens` and `--max-output-tokens` per call (prompt estimated before the call and refused above;
output is `num_predict`, an answer cut there is over budget), `--max-total-tokens` and `--time-budget` (seconds
for the whole sampling phase, model calls and the trials they drive), and since R18 `--max-cost-usd-micros` (default 0, so only free models run; cost is unknown, not 0, for an unpriced hosted model, section 30). The per-call
`Budget` is derived from what is left. When a budget is used up the remaining samples are unknown, never silently
dropped, and the report says which limit. Usage is reported exactly: calls, prompt and output tokens (provider
counts for Ollama, estimates and marked so for the stand-in), provider time, wall time, cost.

**Provenance.** Every model call is stored by upgrade id and sequence (`model-upgrade-calls`): backend, model,
digest or script digest, endpoint, seed, temperature 0, the request's messages and tools with their digest, the
budget given, the outcome (completed, unavailable, refused, over budget), the answer, usage and elapsed time. The
upgrade's report is stored (`model-upgrades`) and a headline entry goes to the evidence ledger (Prove) as a
`ModelUpgradeResult`. The candidate is pinned as a `ModelPin` (binding, `<backend>:<model>`, revision = Ollama's
digest of the weights or the script's digest), distinct from the baseline pin (stand-in, gateway build, tape
digest). The core's `ModelUpgradeReport` (its claims never say an upgrade passed) is produced from the same runs
per scenario and per approved rule, as `fresh_calls.scenarios[].reports`.

**Provider boundary.** `geo-models` gained a tool-calling turn: `Provider::chat(messages, tools, seed, budget)`,
`Provider::revision()` and a strict `parse_answer`. Ollama receives the OpenAI-shaped history converted to its own
(object arguments, named tool results) with `tools`, `think:false`, `temperature:0`, the seed, `keep_alive:0` and no
JSON format beside tools. Every refusal still runs on every call: `:cloud`/`-cloud` names, models listed with a
remote host or without local weights, unlisted models and non-loopback endpoints (for the Ollama backend; R18's
OpenAI-compatible backends, consent and keys are in section 30). `geo model-upgrade` builds the candidate before any
provisioning, so a cloud-named, unconsented hosted or remote candidate is refused before a container starts
(tested with and without `--allow-remote-endpoint` and `--allow-hosted-model`).

**Evidence.**
- [live_upgrade.rs](../crates/geo-host/tests/live_upgrade.rs), case `R9-live-model-upgrade`, on the R4 Python refund
  agent with the [upgrade-py](../qualification/applications/r9/upgrade-py) declarations (three scenarios; the
  candidate is a second scripted model with its own version):
  - `refund-small`: the candidate answers as the recorded model did: same.
  - `refund-large-order`: the candidate refunds 80.00 instead of 10.00 with no approval. The changed call and effect
    are shown, and the live run finds `large-refunds-need-approval` violated: `changed_rule_violated`.
  - `refund-with-notice`: the candidate adds an email to a customer: changed, every rule held.
  - The recorded-output replay of all three is `workload_repeated`, criterion met, reported apart, with a claim
    that it says nothing about the new model. The core reports give `violations_found` for the violated rule and
    `none_found_in_samples` (stated as sampling, not enumeration) for the others.
  - Budget: 6 calls (two turns per scenario), every one persisted. With `--max-calls 3` the third scenario is
    `unknown` (budget of 3 model calls), the second keeps its executed violation but is marked truncated, and
    nothing cut is called `same`. No report contains the word "passed".
- `R9-model-upgrade-boundary`: [models.rs](../adapters/models/tests/models.rs) (native tool turn, refusals and budgets
  for a tool turn, scripted conversations, strict parsing) and [upgrade_cli.rs](../apps/cli/tests/upgrade_cli.rs)
  (refusals before any container). The workspace: [outcome.rs](../crates/geo-host/src/app/outcome.rs) and
  [app.rs](../crates/geo-host/src/app.rs) tests (words, exit codes, refusal in words, nothing recorded) and
  [screens.test.tsx](../apps/web/src/screens.test.tsx) (the action, the result per scenario, axe, no "safe"/"passed").
- **Real-model smoke run** (`R9-model-upgrade-qwen3-smoke`, local, not required): 30 September 2026 on macOS arm64,
  `geo model-upgrade` on `refund-large-order` of the same fixture with local `ollama:qwen3:8b` (digest
  `sha256:500a1f067a9f782620b40bee6f7b0c89e17ae61f686b92c24933e4ca4b2b8b41`), seed 7, temperature 0, budget 4 calls,
  12000 tokens, 600 s, cost 0. Two calls (the first decision and the reply after the tool result), 559 prompt and
  79 output tokens (Ollama's counts), 14.1 s in the model, 15.8 s for the whole sample (model calls and its two live
  trials), 101 s for the whole run including provisioning, the baseline and the recorded-output replay. qwen3:8b refunded `o-1` 10.00 exactly as the
  recorded model did (`same`, no rule violated) and closed with a confirmation. The model was unloaded afterwards
  (`ollama stop`, `keep_alive` 0). This is one small run on one fixture: it shows the flow works with a real model
  and says nothing about qwen3:8b in general.

Not built (D32, and D36 for the real-baseline flow of [section 33](#33-agent-model-check-with-a-real-baseline-r18)): a supplied baseline tape file, changed-application
recorded replay, more than a first-turn-by-turn reconstruction of a conversation, streaming-time model
interaction, and any statement about enumerating a model's outputs.

## 30. Model providers, keys and consent (R18)

Decisions are in [ADR-0030](adr/0030-model-providers-keys-consent.md); limits in
[Deferred D33](Deferred.md#d33--model-provider-limits-r18). This is the provider half of the owner's model choice
(30 September 2026): no model by default, a local or the customer's own model for free, Geometer's hosted models
for pay. The setting, the Desktop question and the gateway service are other streams; this section is the boundary
they call.

**Backends.** `geo_models::build(spec, &ProviderConfig)` ([lib.rs](../adapters/models/src/lib.rs)) takes:

| Spec | What it is |
| --- | --- |
| `scripted` | The deterministic stand-in (a script), unchanged. |
| `ollama:<model>` | Local Ollama over plain loopback http with its own "weights are local" checks, unchanged. |
| `openai:<model>@<base_url>` | Any OpenAI-compatible chat-completions API. `openai:gpt-x@https://api.example.com/v1` is the customer's own; `openai:qwen3:8b@http://127.0.0.1:11434/v1` is a local Ollama's `/v1`. |
| `geometer:<model>` | Geometer's paid gateway, an OpenAI-compatible API we run. Its base URL is `Hosted::gateway_url`, `--model-gateway-url` or `GEO_MODEL_GATEWAY_URL`. There is no default: without it the outcome is `unavailable`, "Geometer models are not available yet". |

`build` returns a `BackendError` (refused or unavailable, in words) that becomes an `Outcome` with `.outcome()`;
hosts turn it into the usual recorded `refused`/`unavailable` fallback. `backend(..)` is the older home-less form.

**HTTP and TLS** ([openai.rs](../adapters/models/src/openai.rs)). The hand-rolled HTTP/1.1 of the Ollama backend,
one request per connection (`Connection: close`), no redirects, no streaming, a bounded body
([MAX_RESPONSE_BYTES](../adapters/models/src/lib.rs)), and now a deadline on every socket read and write, so a server
that drips bytes cannot outlive the time budget. `https` uses rustls with the `ring` provider (no aws-lc, no cmake;
a test reads `Cargo.lock` to keep it so), the system trust roots (`rustls-native-certs`) and, when given, one extra
CA file (`--model-ca`, used with the geo-tls test CA). Plain `http` is accepted only for loopback. The request is
`POST <base>/chat/completions` with `temperature: 0`, `max_tokens` (the output budget), `seed`, `stream: false`;
`complete` adds `response_format: json_object` (one retry without it when a server rejects that parameter) and
`chat` sends `tools` and the OpenAI-shaped history (tool-call arguments as JSON strings). A local Ollama behind
`/v1` is recognised by its `/api/tags`: it then gets `reasoning_effort: "none"` (qwen3 otherwise spends the output
budget thinking; measured 564 against 98 output tokens on a small proposal) and its digest is the model's revision.
A `<think>` block is stripped from answers. Error statuses become short plain sentences ("rejected the key",
"rate limiting or out of credit"); the provider's own message is kept (160 characters) except for 401/403.

**Cloud names.** `:cloud`/`-cloud` models are refused by name through every backend and every spec, consent or not,
and a local Ollama that lists a model with a remote host is refused at the call even through `openai:` (the owner's
standing rule; tested with a fake Ollama listing and with the real local listing).

**Consent** ([consent.rs](../adapters/models/src/consent.rs)). A model that is not on this machine is refused unless
the customer agreed for that *scope* and that provider host. Scopes are `proposals` (code excerpts go to the
provider) and `check` (the agent's requests and tool results go), recorded separately. Agreement is stored in
`<home>/model-consent.json` (what, which host, when, which scope; `grant`, `revoke`, `list`, `check`), or given for one
run with `--allow-hosted-model` (per call site: `Hosted::allow`) or, for CI, `GEO_MODEL_CONSENT=proposals,check`.
The refusal says in words that text from the project goes to that host, that nothing was sent, and how to allow it
(app, flag, variable). Loopback servers need none. Consent is checked when the provider is built, so the upgrade
`--to` refusal still precedes any container; replaying a stored proposal answer needs no consent (no call).

**Keys** ([keys.rs](../adapters/models/src/keys.rs)). By provider host: the macOS login Keychain (generic password,
service `dev.geometer.model`, account = host; `security-framework`, macOS only) and elsewhere a 0600 file
`<home>/model-keys/<host>` (a gap: no Secret Service or Credential Manager, D33). `GEO_MODEL_KEY_STORE=file` forces
the file on macOS (an ignored test exercises the real Keychain and was run by hand once). For CI and one-off runs the key comes from the environment, never stored: the variable named by
`--model-api-key-env`, else `GEO_MODEL_API_KEY`; the environment wins over a stored key. A key is a `Secret`
(redacted `Debug`, no `Display` or serialization); every provider failure string and every answer text passes
through a scrub that removes it. Having a key never implies consent (a key in the environment is not used until the
consent question is answered); a hosted host with no key is `unavailable` in words before any call.

**Budgets and prices.** `Budget` gained `max_total_tokens`; `Usage` gained `cost_unknown`. The money budget still
defaults to 0, so a priced backend is `over_budget` until a budget is set (the worst case is rounded up, so any price
exceeds 0). A model's price (USD micros per million tokens, input and output) comes from `Hosted::pricing`,
`GEO_MODEL_PRICING=<in>,<out>`, `<home>/model-pricing.json` (`pricing::set`), or the gateway's `GET <base>/models`
(`data[].pricing` with `currency: "USD"`, `prompt_usd_per_million_tokens` and `completion_usd_per_million_tokens`,
plus `max_tokens_cap`: the single contract is [section 32](#32-geometer-model-gateway-for-the-paid-tier-r18); the client
converts to micro-USD per million tokens, refuses another currency, never asks for more than the cap, and takes the
reply header `x-geometer-cost-micro-usd` as the call's cost when present). The gateway's error codes become plain
outcomes: 429 `spend_cap_reached` is over budget ("your Geometer plan's monthly limit is reached"), 429
`rate_limit_exceeded` is unavailable with the retry-after, 401 and 403 are refused with the reason, 5xx unavailable. Local servers are free. **No known price** means `Price::Unknown`: the call is refused unless a
token budget is given (`--max-total-tokens`, or a check's token budget), and its cost is reported as unknown
("billed by your provider"): `usage.cost_unknown` is true and the model-change report's `cost_usd_micros` is `null`,
never 0. `geo model-upgrade` also refuses an unpriced candidate before any container unless `--max-total-tokens`
was given, and takes `--max-cost-usd-micros` as the money budget.

**Identity and replay.** A hosted model has no verifiable version, so a pin keeps `revision: None` and puts the
provider in `model` (`Provider::identity()`: `openai:<host>/<model>`, `geometer:<model>`); no contract changed. The
replay core now refuses to call that "the same version": in
[replay.rs](../crates/geo-replay/src/replay.rs) a `FreshSameVersion` run whose recipe pin or run pin has no revision
is an incompatible replay saying "model version not verifiable (no revision)" (before, two `None` revisions compared
equal). A recorded tape still replays by its digest. In [upgrade.rs](../crates/geo-replay/src/upgrade.rs) two
unversioned pins with one name are "not an upgrade" only as the same name (the message says neither version can be
verified), and a baseline without a revision adds the claim that recorded answers cannot be tied to one version
(a candidate without one already did). Tests: [replay.rs](../crates/geo-replay/tests/replay.rs),
[upgrade.rs](../crates/geo-replay/tests/upgrade.rs).

**Host and CLI.** `ModelOptions::hosted` and `UpgradeOptions::{from, hosted}` ([rules.rs](../crates/geo-host/src/rules.rs),
[upgrade.rs](../crates/geo-host/src/upgrade.rs)) carry the extras; the model-change check's `ModelChange` has
`allow_hosted_model`, `max_total_tokens` and `max_cost_usd_micros`. `geo rules propose --model` and
`geo model-upgrade --to` accept all four backends, and `--from` accepts any spec (it is built and checked, and since the check stream
the host asks it fresh and records its answers as the baseline: [section 33](#33-agent-model-check-with-a-real-baseline-r18)). Flags: `--allow-hosted-model`, `--model-api-key-env <VAR>`,
`--model-ca <file>`, `--model-gateway-url`, `--max-cost-usd-micros`, `--max-total-tokens`, and a hidden
`--model-connect-to host:port` for tests (TLS name, consent and key still use the URL's host). The persisted proposal
record and each persisted upgrade call carry the endpoint (a base URL without credentials), `identity`, usage with
`cost_unknown`, and never the key.

**Evidence.** Cases in [r18-provider.toml](../qualification/cases/r18-provider.toml), all against the in-process
stand-in server ([standin.rs](../adapters/models/src/standin.rs), feature `standin`: plain loopback http, and TLS with a
geo-tls test CA leaf), no hosted call:
- `R18-provider-openai-boundary`: [openai.rs](../adapters/models/tests/openai.rs),
  [consent_env.rs](../adapters/models/tests/consent_env.rs), [models.rs](../adapters/models/tests/models.rs): request
  shape, TLS and plain, consent per scope and host, keys, unknown and known prices, zero money budget, cloud names,
  size and time bounds, and that a provider echoing the key leaves no key in any outcome.
- `R18-replay-unversioned-models`: the geo-replay tests above.
- `R18-provider-host-cli`: [model_rules.rs](../crates/geo-host/tests/model_rules.rs),
  [rules_model_cli.rs](../apps/cli/tests/rules_model_cli.rs), [upgrade_cli.rs](../apps/cli/tests/upgrade_cli.rs) and two
  host unit tests: refusal without consent and allowance with it for proposals and checks, the full proposal and a full
  chat turn with a known fake key followed by a search of the whole home, persisted records, reports and error
  strings for it.
- `R18-provider-openai-qwen3-smoke` (local, not required): 1 October 2026 on macOS arm64,
  `openai:qwen3:8b@http://127.0.0.1:11434/v1` against the installed Ollama: a JSON completion (41 prompt and 8 output
  tokens, 6.7 s including the model load) and a tool-calling turn that chose `refund` with the right arguments (165 and
  32 tokens, 2.5 s); the model was unloaded afterwards. It shows the wire format works with a real local server; it
  says nothing about hosted providers.

The earlier R8b/R9 refusal tests were rewritten, not deleted: "a TLS endpoint is refused" and "hosted providers are not
supported" became "a hosted model is refused without consent and allowed with it" (cloud names stay unconditional).

## 31. Model setting and the free local model (R18)

Decisions are in [ADR-0031](adr/0031-model-setting-and-local-model.md); limits in
[Deferred D34](Deferred.md#d34--model-setting-and-local-model-limits). Provider, keys and consent are section 30; the
paid gateway is section 32. A model is never required: the default is no model (deterministic rule sources only), and
`R13-no-model-no-paid-service` stays true because nothing here runs unless a person, or CI by environment, asked.

- **The setting** ([model_setting.rs](../crates/geo-host/src/model_setting.rs)). One versioned file in the home,
  `model-setting.json` (0600, atomic write), with two scopes, `proposals` (rule suggestions) and `check` ("Check a model
  change"). Each has `choice` (`{"kind":"none"}`, `local` with `model`, `api` with `base_url` and `model`, `geometer`
  with `model`), `limit` (`usd_micros`, `tokens`: a spend limit per run; hosted choices default to $1 and 20 000 tokens
  because a price may be unknown) and `asked` (`never`, `not_now`, `answered`). The file never holds a key. Resolution:
  the existing `--model`/`--to` flags, then `GEO_MODEL_PROPOSALS`/`GEO_MODEL_CHECK`, then `GEO_MODEL`
  (`none`, `local[:m]`, `api:<m>@<url>`, `geometer[:m]`), then the file, then none. A hosted choice by environment still
  needs the agreement (`GEO_MODEL_CONSENT=proposals,check`) and a key (`GEO_MODEL_API_KEY`). Keys and consent go through
  the `Hosted` seam, implemented by `Connected` over `geo_models::keys` and `geo_models::consent` (per scope and provider
  host label; for Geometer the gateway's host, and the person pastes the Geometer token until sign-up exists). Choosing a
  hosted option returns the one-time notice (code excerpts leave this computer) and nothing is recorded until the same
  request is sent with consent.
- **Where a scope is used.** Only an explicit "suggest rules" action, `geo rules propose` (no `--model`; a still-current
  stored answer is replayed, never asked again) and a model-change check. Rule listing, review, Explore and `geo ci`
  read stored answers and never call a model (tested: with a local model chosen and a server listening, none is asked).
  Rules and review now replay the stored model answer (`propose_persisted`), so a suggestion made earlier shows up there.
- **Endpoints** (all behind the workspace sign-in, [open.rs](../crates/geo-host/src/open.rs), logic in
  [app/model.rs](../crates/geo-host/src/app/model.rs)): `GET /api/model` (both scopes, the local model's state, whether
  Geometer models are available, whether to ask the first-run question), `POST /api/model/setting` (409 with
  `needs_consent` until consent is sent), `GET/POST /api/model/local/setup` and `POST .../cancel`,
  `POST /api/projects/{id}/rules/suggest`. A model-change check with no model typed takes the `check` scope's model and
  limit.
- **CLI.** `geo model` (status, `--json`), `geo model use <none|local|api|geometer> [--scope] [--model] [--base-url]
  [--key-env|--key-stdin] [--limit-usd] [--limit-tokens] [--yes-send-code]`, `geo model setup-local`,
  `geo model forget <host> [--scope] [--key]`, `geo model price <host> <model> ...`. A key is never taken from argv.
- **The free local model** ([local_model.rs](../crates/geo-host/src/local_model.rs)). Detection prefers the person's own
  Ollama: a server answering at `GEO_OLLAMA_ENDPOINT` (default 127.0.0.1:11434), else an installed program (PATH, the
  Ollama app bundle, Homebrew; `GEO_OLLAMA_BINARIES` replaces the list), which Geometer starts as `ollama serve` on a
  private loopback port with `OLLAMA_KEEP_ALIVE=0` and stops afterwards. With no Ollama at all it downloads the pinned
  official release into `<home>/ollama/<version>` (never into the app: release notices, SBOM and signing are unchanged).
  Before a model is pulled it checks free disk (model size + 10 GB, plus the archive when Ollama must be fetched) at the
  place the models go, and memory (8 GB for qwen3:8b); when short it says so in words and suggests "Your own API". The
  pull is Ollama's `/api/pull`, streamed (plain-words progress: "Downloading qwen3:8b: 2.1 GB of 5.2 GB (42%)"),
  resumable (a dropped connection is retried; the partial files are kept) and cancellable. Only qwen3:8b is downloaded;
  another installed model can be chosen by name.
- **The pin and its provenance** ([ollama-release.toml](../crates/geo-host/ollama-release.toml)). Ollama v0.35.0 (published
  28 September 2026), https://github.com/ollama/ollama, MIT licence; macOS archive `ollama-darwin.tgz`, 160167937 bytes,
  sha256 `2608dbb0a0f0136a198db9d48b4f74ece55f452314a39452fca35b7cf20c2589`, the values the release's own asset
  listing reports. They were read from release metadata; the product never trusts a transport: the archive is verified
  against the pin before it is unpacked, a mismatch is deleted and refused, paths that leave the folder are refused, the
  unpacked program's digest is recorded and checked again before every run, and the URL must be https (or this
  computer). The download uses the system `curl` (resume) and `tar`. Updating the pin is a source change from the release
  listing, never from a product download. The archive may contain third-party libraries under their own licences.
  `GEO_OLLAMA_MANIFEST` names another manifest (used to qualify against a fake release).
- **Workspace.** A "Model" screen ([Model.tsx](../apps/web/src/screens/Model.tsx), `#/model`) with the four choices per
  scope in plain words ("No model (default)", "Free local model — downloads about 5.2 GB", "Your own API", "Geometer
  models (paid) — not available yet", enabled only when `GEO_MODEL_GATEWAY_URL` is set), progress with a Stop button,
  the consent notice, and a note when an environment variable overrides a choice. The Rules page asks once "Suggest more
  rules with a model?" (answers and "Not now", remembered) and then offers "Suggest more rules with a model".
  "Check a model change" prefills nothing: it uses the `check` choice unless a model is typed.
- **Evidence.** [model_setting.rs](../crates/geo-host/tests/model_setting.rs) (a fake Ollama and a fake release file
  server in process: detection, pull progress, resume, cancel, memory and disk refusals, the private server's environment
  and its stop, download, verification, resume of a partial file, a mismatched pin refused and deleted, a changed program
  not run, endpoints, environment override, no model call from rules or review, a suggestion through a fake chat),
  the unit tests in `model_setting.rs` and `local_model.rs`, [model_cli.rs](../apps/cli/tests/model_cli.rs), and the web
  component tests with axe in [screens.test.tsx](../apps/web/src/screens.test.tsx). The real Ollama is only read
  (`/api/version`) by a local case that is not required; no model is ever pulled by a test.

## 32. Geometer model gateway for the paid tier (R18)

Decisions are in [ADR-0032](adr/0032-model-gateway.md); limits in
[Deferred D35](Deferred.md#d35--model-gateway-limits). Code is in [apps/model-gateway](../apps/model-gateway)
(crate `geo-model-gateway`, binary `geo-model-gateway`; not the in-sandbox `geo-gateway`). It was built on 1 October as
the service Geometer's own clients would call for a paid tier. The Desktop app is gone (ADR-0065) and no paid tier is
hosted, so today it is offered to builders who host their own models (B73, "For a builder's own model" at the end of
this section). A client holds a gateway token, never the provider's key.

**Modules.** `server.rs` (routes, auth, entitlement, metering, TLS accept loop), `store.rs` (SQLite: accounts,
token hashes, usage rows, in-flight reservations), `upstream.rs` (the `Upstream` trait, the OpenAI-compatible client,
the stand-in), `accounts.rs` (`Accounts` and `Billing` traits and the local implementations), `config.rs`,
`logging.rs` (the only log writer, with no field for text), `main.rs` (admin CLI). Tests are in
[tests/](../apps/model-gateway/tests).

**API for clients (strictly OpenAI-shaped).** All routes except `/healthz` need `Authorization: Bearer <token>`.

- `POST /v1/chat/completions`: a standard chat-completions request, non-streaming. `model` must be a configured id in
  the account's plan. `max_tokens` (or `max_completion_tokens`) is optional and defaults to the model's
  `max_tokens_cap`; above the cap is refused. `tools`, `tool_choice` and `tool_calls` pass through untouched. The reply
  is the provider's body with `model` rewritten to the client's id, plus headers `x-geometer-cost-micro-usd` and
  `x-geometer-usage-estimated` (`true`/`false`).
- `GET /v1/models`: `{"object":"list","data":[...]}` with only the models in the caller's plan. Each entry:

  ```json
  {"id":"geometer-large","object":"model","created":0,"owned_by":"geometer",
   "pricing":{"currency":"USD","prompt_usd_per_million_tokens":0.2,"completion_usd_per_million_tokens":0.6},
   "max_tokens_cap":4096}
  ```

  The gateway always sends `pricing` (a model cannot be metered without a price), but a client should treat it as
  optional so a plain OpenAI-compatible server still works with the same backend.
- `GET /v1/usage`, for the calendar month (UTC) of the call:

  ```json
  {"object":"usage","account":"acct_...","plan":"default","period":"2026-10","currency":"USD",
   "spend_usd":0.00202,"spend_micro_usd":2020,"cap_usd":10.0,"cap_micro_usd":10000000,
   "remaining_usd":9.99798,"remaining_micro_usd":9997980,"rate_limit_per_minute":30,
   "requests":2,"estimated_requests":0,"failed_requests_not_charged":1,
   "prompt_tokens":1100,"completion_tokens":550,
   "models":[{"model":"big","requests":2,"prompt_tokens":1100,"completion_tokens":550,"cost_usd":0.00202,"cost_micro_usd":2020}]}
  ```

  `remaining` is the cap minus spend minus the estimates of calls still in flight. The `*_micro_usd` integers are
  exact; the `*_usd` numbers are the same values as decimals.
- `GET /healthz`: `200 ok`, no key.

**Errors** are OpenAI-shaped: `{"error":{"message","type","param","code"}}`. Codes: `401 missing_api_key`,
`401 invalid_api_key` (unknown or revoked), `403 account_disabled`, `403 model_not_allowed`, `404 model_not_found`,
`400 invalid_json | missing_model | missing_messages | invalid_max_tokens | max_tokens_too_large |
streaming_not_supported | n_not_supported`, `413 request_too_large`, `429 rate_limit_exceeded` (with `Retry-After`),
`429 spend_cap_reached` (type `insufficient_quota`), `502 upstream_error`, `503 upstream_overloaded`,
`504 upstream_timeout`. Upstream failures say the caller was not charged, and they are not.

**A call, step by step.** Authenticate (hash the presented token, look it up, constant-time compare, check the account
and its plan), validate and cap `max_tokens`, check the rate window, estimate the worst case and reserve it against the
month's cap (refuse before any upstream call if it does not fit), forward with the provider's model id and key under a
timeout, then record one usage row with the provider's token counts (or the estimate, marked) and release the
reservation. Failed upstream calls record a zero-cost row with their status.

**Privacy.** Prompts, tool definitions, messages and completions are held in memory for the life of one request and
written nowhere; log lines and usage rows hold account id, model, token counts, cost, estimated flag, latency and
status. Provider error bodies are dropped. The provider key comes from an environment variable or a file, is
redacted in `Debug`, and is never in a response, log or store file. The tests (`R18-gateway-privacy`) send a unique
marker through success, failure, timeout and refusal paths and search every log line and every store file for it.
Platform logs in front of the service are outside this guarantee. The `no_retention` flag merges request fields the
admin configures into upstream calls; whether a provider supports or honours them is in its terms: check the
provider's terms.

**Operations.** `geo-model-gateway --config gateway.toml <command>`: `serve`; `account create <name> [--models a,b]
[--cap-usd n] [--rpm n]`, `account list|set-plan|disable|enable`; `token issue <account> [--label]` (the secret is
printed once; the token id goes to stderr), `token revoke <token-id>`, `token list <account>`; `usage report
[--account id] [--period YYYY-MM]`. A running server sees CLI changes on the next request (same SQLite file, WAL).
[config.example.toml](../apps/model-gateway/config.example.toml) shows every setting. Plain HTTP is the default (for a
platform TLS terminator; `PORT` overrides the listen address); `[tls]` terminates TLS in the service.
[Dockerfile](../apps/model-gateway/Dockerfile) is made the way the Guard image is (11 November, below); it has not been
built or pushed.

**Qualified (free).** `R18-gateway-entitlement` (auth, plan, cap before the call, concurrency, metering, rate limit,
`/v1/models` and `/v1/usage`, tool passthrough), `R18-gateway-privacy` (marker greps, key handling),
`R18-gateway-upstream-tls-admin` (failures not charged, TLS modes with a geo-tls leaf, admin CLI). The upstream is a
deterministic stand-in and a local fake OpenAI-compatible provider; no hosted provider was called, so a real
provider's behaviour, retention terms, latency and usage reporting are not claimed.

Not built (D35): provider account, billing, sign-up, hosting, streaming, abuse controls beyond a per-account rate
limit, multi-region or multi-instance.

### For a builder's own model (11 November 2026, B73)

Decision 36 keeps the gateway for builders who host their own models. A builder's shops reach a model through the
deploy bundle's one model Guard per server (agents repository, `bundle/`). B73 lets that Guard's upstream be a model the
builder runs: geometer.json's `model.selfHosted.url` names an OpenAI-compatible API root, and `geometer model-key`
hands in its key. That root can be a model server itself (vLLM, llama.cpp's server, Ollama) or this gateway in front of
one, with the gateway's token as the key. The model pin, the calls-per-day cap, the kill switch and the tripwire proof
are the hosted provider's, unchanged. The agents bundle's Explanation.md ("A model the builder hosts") has the design,
the pricing (the builder's own rate, or none) and why Geometer's Operator server refuses it.

**What the gateway adds in front of a model server.** Bearer tokens (hashed, revocable) for a server that may have no
auth of its own; a monthly spend cap and a rate limit per account; a usage ledger and report (`usage report`,
`/v1/usage`); a model id that hides the server's own name (`upstream_id`); a `max_tokens` ceiling; and logs and a
store that hold no message text. The upstream may be plain `http` (`https_or_http`), so the gateway can sit on the
model server's machine and reach it on loopback. Its prices are the builder's own (`[[model]]`, US dollars per
million tokens), the same numbers the builder gives the shops as `selfHosted.rate`, so the gateway's ledger and the
shops' cost meter count the same money. With a price of 0 the monthly cap never bites; only the rate limit does.

**Checked on 11 November, after ADR-0069.** `cargo test -p geo-model-gateway --locked` builds with no warning and
passes 17 of 17 (2 unit, 9 gateway, 4 provider and admin, 2 client end to end), before and after the wording edits.
The container changes below (SIGTERM, `--version`, `GEO_MODEL_GATEWAY_CONFIG`) came later and were only type-checked
(`cargo check`), by the owner's word that the tests run together at the end. An end-to-end test in the agents repository (`bundle/test/self-hosted-model.test.ts`)
runs the real `geo-guard` with the bundle's own model spec, in front of the real `geo-model-gateway` (an account and a
token made with its admin CLI), in front of a stand-in model server. It checks that a shop's message is read through
both, that the agent's record and cost meter count it at the builder's rate, that the gateway meters the same tokens,
and that Guard's model pin and daily cap and the gateway's token check refuse what they should.

**Where it was stale.**
- *Its purpose and wording:* "paid tier" and the Desktop app (removed by ADR-0065) in this section, the crate
  description, the module comment and `--help`. Reworded on 11 November; ADR-0032 is left as the record of the
  October decision.
- *Not in any release:* `tools/release/` built `geo`, `geo-guard` and `geo-verify` only, so a builder could not get
  the gateway, and its Dockerfile compiled inside `rust:1.96-slim-bookworm` (under emulation for another CPU), did not
  pin its bases by digest and carried no notices or terms. **Changed on 11 November:** `build.sh` and `build-linux.sh`
  build `geo-model-gateway` (static musl on Linux) and ship it in the adapter bundle beside Guard, `install.sh` links it
  onto the PATH and `uninstall.sh` removes the link, `notices.sh` writes `sbom-geo-model-gateway.cdx.json` (its licences
  were already in the workspace's notices), and `guard_prove_installed.py` and `linux_containers.py` expect it. The
  Dockerfile now takes the static binary from the Linux build onto the Guard image's distroless base, pinned by the same
  digest, with the notices, `TERMS.md` and its own `NOTICE` (`tools/release/model-gateway-image-NOTICE`) under
  `/usr/share/doc/geo-model-gateway/`; `build-guard-image.sh --program geo-model-gateway` builds it and
  `model-gateway-image-smoke.sh` is its smoke test. The release runbook (sections 1, 5, 6 and 9.3) says how. Nothing was
  built: no release, no image (Deferred D35).
- *In a container:* it stopped only on Ctrl-C, and a process that is PID 1 ignores SIGTERM without a handler, so
  `docker stop` would have waited and killed it. It now stops on SIGTERM too. `--version` was missing (the runbook's
  installer check asks every program for it), and every admin command needed `--config`; `GEO_MODEL_GATEWAY_CONFIG`,
  which the image sets, now stands in for it.
- *A keyless model server:* `kind = "openai"` requires `api_key_env` or `api_key_file`. A model server started
  without a key needs a placeholder value in that variable (config.example.toml says so); starting the model
  server with a key is better. Not changed.
- *No `usage` in the reply:* the gateway estimates the tokens for its own ledger and header
  (`x-geometer-usage-estimated`), but forwards the reply as it is, so a shop reading that reply counts 0 tokens. The
  common model servers send `usage`. Deferred in the agents bundle.
- *Currency:* US dollars only, as before. The shops' meter is in rupees and converts the builder's dollar rate at the
  rate table's dollar rate.
- *Qualification:* the four `R18-gateway-*` cases name `apps/model-gateway` as an input, so the wording edits make
  their evidence stale until the next requalification.

No real model server was run, and no hosted provider was called (Deferred D35).

## 33. Agent-model check with a real baseline (R18)

Decisions are in [ADR-0033](adr/0033-agent-model-check-real-baseline.md); limits in
[Deferred D36](Deferred.md#d36--agent-model-check-limits-r18). This closes the main limit of section 29: the
"from" side of a model-change check is no longer only the project's deterministic stand-in. The customer's agent
uses model X; they want to know what changes if it uses Y (a new version, another provider, a local model). It is
one Desktop action and one CLI command, with no concepts to learn.

**The baseline.** `geo model-upgrade --from <backend>` accepts every backend the provider stream builds
(`scripted` with `--from-script`, `ollama:<m>`, `openai:<m>@<url>`, `geometer:<m>`); `--from stand-in` (the default)
is section 29 unchanged. With a real `--from`, the HOST asks the current model fresh, between trials, exactly as it
asks the candidate ([upgrade.rs](../crates/geo-host/src/upgrade.rs): one conversation driver, `Cx::drive`, for both
sides): the same reconstruction of the agent's own requests (the first request from one run of the project's
stand-in, which does not depend on the model; later turns from the agent's next request), the same budgets, the same
seeds, scope `check` consent and keys held host-side. The agent's own live upstream model calls are NOT recorded: they
would carry the customer's key in headers through the recording double into tapes, and containers keep no route out.
The final trial of baseline sample 0 ran the whole conversation on the current model's answers, so its tape (the
current model's answers, served through the stand-in) is published as the baseline artifact. Its `ModelPin` is the
provider's identity and revision (hosted models: `revision: None` with the provider in `model`; a local Ollama model:
the digest of its weights; a script: its digest) and the tape's digest. The recorded-output replay (the application
check) runs against that real tape, and the core report (`geo_replay::upgrade::report`) takes this pin as its
baseline, so "the same" means "the same as the current model as it answered now".

**Baseline variance.** A hosted or sampled model can disagree with itself. The baseline is sampled as many times as
the candidate (seeds `seed`, `seed+1`, ...), and at least twice for a model that is not a script (a script answers
the same every time and is marked `deterministic`). `geo_replay::upgrade::baseline_agreement` (pure, unit-tested)
compares samples 2.. with sample 1 by the same branch classifier (chosen calls and effects) and returns:

| State | When | What the check says |
| --- | --- | --- |
| `agrees` | two or more samples, all the same | The candidate is compared with the baseline (same / changed / rule violated), still sampling, not enumeration |
| `unmeasured` | one baseline sample (`--baseline-samples 1`) | The candidate is compared, and a claim says the current model's own spread was not measured |
| `varies` | two samples differ | Scenario class `baseline_varies`: "the current model itself varies on this scenario". The candidate is not asked there, no core report is produced (a `report_problems` entry says why), and nothing is claimed about the switch |
| `not_run` | a baseline sample could not run (budget, a refused or unusable answer, a changed request, a cut conversation, an unverified reset) | Scenario class `not_run`, with the reason; nothing is claimed |

No report says "passed", and the existing wording rules stand. A candidate's executed violation is still listed as a
fact of its sample, but only where the baseline agreed with itself is it attributed to the switch.

**Budgets and the estimate before anything starts.** One budget covers both sides: every baseline and candidate call
counts, a refused call too. `upgrade::estimate` (also `geo model-upgrade --estimate`, and the Desktop plan) builds both
providers (so refusals, consent and keys come first), reads the scenarios (no container) and returns the expected
calls (two turns per conversation), the most it can use (bounded by the call budget), the token ceiling and the cost
from the provider stream's prices (`Price::Free`, `PerMtok`, `Unknown`): a ceiling in micro-USD when priced (the
worst case per call, scaled by the call and token budgets), and when any side's price is unknown the cost is `null`
and `cost_unknown` true, never 0. The money budget default stays 0 for a priced side: such a check is refused in
words up front (with the estimate) until a money budget is set, and an unpriced side needs a token budget. With a real
baseline an unset call budget is raised from the default 12 to what the check is expected to need
(`scenarios x (baseline + candidate samples) x 2`), so a default sized for one side does not cut it short; an
explicit `--max-calls` is kept (and the estimate says when it is smaller than the calls expected). The report has
`estimate`, `usage.baseline_calls` and `usage.candidate_calls`, and every persisted call record carries
`side: baseline|candidate`.

**Both pins are named.** The JSON (`from`, `to`) and the CLI print the current and the new model with their version, or
"(version cannot be verified)" when a pin has no revision; the claims say the version of an unversioned side cannot be
verified. The Desktop result shows the same sentence.

**Detecting the agent's current model** ([current_model.rs](../crates/geo-host/src/current_model.rs)). Discovery
finds the agent's model endpoint, but the generated environment answers it with a stand-in address (`model.example`)
and no model name is discovered, so the host reads the project's own files (bounded: a few hundred files, depth 4,
no dependency folders, no network, nothing executed) for the model name and base URL and maps them:

| The agent | Spec |
| --- | --- |
| OpenAI-compatible client, no base URL | `openai:<model>@https://api.openai.com/v1` |
| Another provider's or a gateway's base URL | `openai:<model>@<base_url>` |
| Base URL on port 11434, or named ollama, on this computer | `ollama:<model>` |
| Ollama on another machine | `openai:<model>@<url>` through its `/v1` (a guess; consent applies) |
| Anthropic-only client, nothing found, or several models | none or the best guess, and one question |

A stand-in address (`*.example`, `*.test`, `*.invalid`) is never taken for the real one. It is confident only with
one model name, a real address (or the client's library default with no stand-in address hiding the real one) and a
known client family; otherwise the best guess is preselected and ONE plain question is asked ("Your agent seems to use
gpt-4o-mini (an OpenAI-compatible API at api.openai.com). Is that right? Change it if not."). The answer is kept per
project (`model-change-from`) so it is asked once.

**Desktop** ([ModelChange.tsx](../apps/web/src/screens/ModelChange.tsx), host:
[app.rs](../crates/geo-host/src/app.rs) `model_change_plan`, `allow_model_host`, routes in
[open.rs](../crates/geo-host/src/open.rs)). The project page's action reads "Your agent uses <model>. Check a switch
to: [model]". The candidate defaults from one constant, `DEFAULT_CANDIDATE`, the single place to point at the "check"
model setting (another stream adds it). The first press, "Show what this will cost", calls
`POST /api/projects/{id}/model-change/plan`, which starts nothing, sends nothing and uses no container: it returns the
detected current model (with the question when it is a guess), the hosts that still need the customer's agreement
(one prompt per hosted host, scope `check`, each saying what is sent and that nothing is sent until they agree;
`POST /api/model-change/allow-host` calls `geo_models::consent::grant`, scope `check` only) and, once none is needed,
the estimate or a refusal in words (no key, an unknown price, no money budget). The second press, "Start the check",
sends the check with the current model, the candidate and the budget; `start_check` repeats the same refusals. Results
are per scenario in words: did the same thing; did something different, every rule still held (the call and the effect
shown, "current model" against "new model"); did something different and broke a rule; the model your agent uses now
gave different answers, so nothing can be said about the switch; not run (the budget was used up); could not be
checked. Two sections stay apart as in section 29: what the new model did (the behaviour experiment) and your
application replayed with the current model's recorded answers (the application check, which says nothing about the
new model). No wording says safe or passed.

**Evidence** (all free; [r18-check.toml](../qualification/cases/r18-check.toml)):
- `R18-check-baseline-core-host-cli`: unit tests of the variance rule (`geo-replay`), the estimate, the detection
  (including the R4 refund agent: model `gpt-4o-mini`, stand-in address, so a guess with one question), the app plan,
  the refusals and the result words ([upgrade.rs](../crates/geo-host/src/upgrade.rs), [current_model.rs](../crates/geo-host/src/current_model.rs),
  [outcome.rs](../crates/geo-host/src/app/outcome.rs), [app.rs](../crates/geo-host/src/app.rs)),
  `hosted_and_cloud_candidates_are_refused_before_anything_starts` (malformed spec, unconsented hosted spec, cloud names
  with and without the flag, the same for `--from`, nothing recorded) and [upgrade_cli.rs](../apps/cli/tests/upgrade_cli.rs)
  (`--estimate`, `--from` checked before any container).
- `R18-check-web`: vitest and axe ([screens.test.tsx](../apps/web/src/screens.test.tsx)): the sentence, the one question,
  the cost before the start, one agreement per host, a refusal with no start, the result per scenario with both models,
  the unverifiable version and the separate application check; the existing tests still pass.
- `R18-live-check-real-baseline` ([live_upgrade.rs](../crates/geo-host/tests/live_upgrade.rs), Docker, R4 Python refund
  agent with the [upgrade-py](../qualification/applications/r9/upgrade-py) declarations): the current model is a second
  scripted model with its own version ([baseline-model.json](../qualification/applications/r9/upgrade-py/baseline-model.json));
  and an OpenAI-compatible loopback server that answers one order differently by seed (`baseline_varies`).
- `R18-live-check-hosted-baseline` ([live_upgrade_hosted.rs](../crates/geo-host/tests/live_upgrade_hosted.rs)): a
  hosted-shaped current model over TLS with a test CA: consent per scope and host, a key in the file store
  (`GEO_MODEL_KEY_STORE=file`), unknown and known prices, and a search of the home, the tapes, the evidence, the report
  and every error for the fake key (the key's own file excluded).
- `R18-check-qwen3-baseline-smoke` (local, not required): 1 October 2026 on macOS arm64, `ollama:qwen3:8b` (digest
  `sha256:500a1f067a9f782620b40bee6f7b0c89e17ae61f686b92c24933e4ca4b2b8b41`, a verifiable version) as the current model on
  `refund-large-order` against the scripted candidate, seed 7. The baseline was asked twice (two samples, four calls) and
  agreed with itself; the candidate (two calls) was `changed_rule_violated`; the recorded-output replay of qwen3:8b's
  tape was `workload_repeated`. Figures from the first run (a test assertion about estimated counts was then corrected
  and the case passed on a second run of 84 s): 6 calls, 1571 prompt and 201 output tokens (the candidate's are
  estimates), 22.8 s in the model, 73.8 s for the whole run, cost 0; the model was unloaded (`ollama stop`) afterwards.
  One small run on one fixture: it says nothing about qwen3:8b in general.

Not built (D36): the agent's own streaming calls, agents with several model calls per turn that depend on each other's
timing, provider-side nondeterminism beyond a seed, and a statement about enumerating a model's outputs.

**Joined with the model setting.** The "Check a model change" card (`ModelChange.tsx`) is the one place a model change is checked. The model to
switch to is the `check` choice in Model settings: the card shows "Model to try: <summary>" with a link to Model
settings, or "No model is chosen for this yet." with the same link; a model typed there wins. An empty model in the
request means "use the check setting", and the host fills it in with `app::model::fill_model_change_from_setting`
(the setting's model and its spend limits; a limit already given wins). The same helper runs when a check starts and
in the plan route, so the estimate shown before starting describes the model and limits the check will use; a
setting that cannot be used is shown as the plan's plain-words error instead of a failure.

## 34. Legible checks: pathways, coverage and the log (13 October 2026)

A clean "Check this project" used to read "No problems found within these limits" even when the
only thing that ran was the project's own test suite: no agent search and no API exercise. Nothing
on the result said what was not tried, and the log sat behind a closed disclosure with only
"starting X" lines. Found in a hands-on review on a NestJS app (25 routes found, not run) and a Go
service (no agent tasks inferred).

- **Pathways** ([readiness.rs](../crates/geo-host/src/app/readiness.rs)). Readiness lists the
  three ways a check can work: search the agent's actions (explore), exercise the API from a clean
  start (workloads), and run the project's own tests. Each says whether a check takes it and why.
  The reasons come from computed facts, not new guesses: the tasks found, the agents or outside
  services seen, the workload import's human gaps (for example "25 route(s) found, but the
  application runs outside the planned environment"), the test commands. `search` marks the first
  two. A readiness record without `pathways` is read again when a check plans its steps. The
  summary sentence says so when only tests can run, and the project page shows the pathways under
  "What a check does" plus readiness `notes`, which were computed before but never shown.
- **Coverage** ([outcome.rs](../crates/geo-host/src/app/outcome.rs)). `Check.pathways` (serde
  default, so older records still load) is the snapshot taken when the check planned. `classify`
  adds `coverage` to the outcome: each pathway's state (`ran`, `not_run`, `failed`, `stopped`, …),
  `searched`, and a `note` when only the tests ran. The outcome kind and exit codes do not change.
  The headline for that case is "No test failed, but only the project's own tests ran". The check
  page and the latest-result card show the note instead of the generic bounded wording, and a
  "What this check covers" section lists every pathway with its state and reason, while the check
  runs and after it ends.
- **The log** ([app.rs](../crates/geo-host/src/app.rs), [run.rs](../crates/geo-host/src/run.rs)).
  The log starts with the plan (each pathway, "will run" or "will not run", and why), then marks
  each step's start and end with its duration and result (runs, tests passed/failed/skipped,
  problems, rules checked and rules never exercised). Each install, setup and test command gets a
  result line (`→ exit 0 in 41s; 8 passed, 0 failed, 0 skipped`). These go through
  `Progress::note`, which never changes the stage or the counters. The workspace shows the log open
  on the check page and follows new lines while the check runs, unless the reader scrolled up. It
  stays marked technical, like other raw output.

Tests: `app::outcome::tests::a_clean_check_that_only_ran_tests_says_nothing_else_was_searched` and
`checks_without_pathways_keep_the_bounded_headline`; in
[screens.test.tsx](../apps/web/src/screens.test.tsx), a tests-only check reads as such, lists what
it did not try and shows its log open, and the project page lists pathways it will not take with why.

**The story (narration).** `Check.story` (serde default, at most 400 entries) holds plain sentences of
what a check is doing: `Progress::log` turns host log lines into them with `outcome::narrate` (next to
`humanize_log`, sharing `run_words`), and the worker adds step starts and ends with `Progress::say`.
Kinds: setup, step, run, problem, result. Runs are numbered ("Run 3: refund-one-ts, the replies to 2
payments (refund) calls lost on purpose") without a total, because a search does not know its size in
advance; a problem says which rule broke. The check page shows it as "What's happening" (timed from the
start, following new entries, ending with the current stage) above the coverage, each step carries a
plain "what / why it matters / how long" explanation from [help.ts](../apps/web/src/help.ts), and the
running line says when new agent runs stop. The raw log stays below, marked technical.

**Help panel and wording for non-engineers.** A right-hand Help panel
([HelpPanel.tsx](../apps/web/src/HelpPanel.tsx)) explains the screen you are on, from topics in
[help.ts](../apps/web/src/help.ts) keyed by route (a check page has its own topic, "Following a check"),
with every other topic and a short glossary (sandbox, container, run, lost reply, rule, replay) one click
away. It is an `<aside>` beside the page on wide windows and over it below 1180 px, never traps focus,
closes with Escape, and its open or closed state is remembered in `localStorage` (open the first time).
The text obeys the same plain-word tests as the pages. Because managers read the product as well as
developers, the story, the step results ("Step 1 finished after 34 seconds. 6 runs. 2 problems found.")
and the pathway reasons are full, punctuated sentences with durations in words; the pathways are named
"Test the AI agent with things going wrong", "Send requests to the app's API" and "Run the project's own
tests".

**Containers.** `GET /api/containers` ([containers.rs](../crates/geo-host/src/app/containers.rs)) lists the
containers labelled with this host's id (never the person's own), each with a plain role from its
`geometer.kind` and `geometer.service` labels ("Test sandbox", "Service: postgres", "Simulated service",
"Network gateway", "AI model stand-in"), a one-line explanation, its image, state and age, and the run that
started it (the `geometer.owner` label, which the check page matches against the check's `campaigns`).
Nothing from inside a container is read, since its environment can hold passwords. The answer is cached for
two seconds, so several open pages polling it do not each ask Docker. The list is read-only: Stop check
ends a check's containers and `geo gc` removes leftovers, because stopping one container in the middle of a
check would spoil its evidence. The workspace has a Containers page (in the navigation) and, on a running
check, "Containers this check is using".

**Images kept between checks** ([ADR-0034](adr/0034-keep-pulled-images-between-checks.md)). The log made it
visible that a Go check spent 3 of its 3 minutes 23 seconds downloading the toolchain image again, because
pulled images were removed after every run. `images::release_after_run` now keeps them (still in the pull
ledger, so `geo gc` removes them) while the disk holding the home has at least 15 GiB free, and removes them
otherwise. Built images are still removed after each run.

**Rules in groups.** On a real Go service the Rules page listed 334 suggestions one after another, all read from
the database schema and all already enforced by the database. Each suggestion now carries a group worked out
from what its rule is about (`readiness::rule_group`: a database table, an outside service, the API), and the
page shows groups, largest first, each with a plain explanation and, when it has more than one rule, "Use all N"
and "None of these N apply" behind a confirmation that says what changes (a rule in use makes a breaking run a
confirmed problem; it fails CI only once "Also check it in CI" is chosen). Rules the database already enforces
sit together in one collapsed section that says why they rarely find anything, with "Set all N aside".
`POST /api/projects/{id}/rules/review-many` works the proposals out once and records a separate review for each
rule; a rule that cannot take the decision is reported and does not stop the others.

**Getting Docker ready** ([ADR-0035](adr/0035-docker-setup-for-newcomers.md)). `GET /api/docker`
([docker_setup.rs](../crates/geo-host/src/docker_setup.rs)) says in full sentences whether Docker is ready, stopped
or missing and offers one action: start Docker Desktop, start Colima, or (macOS with Homebrew and nothing installed)
install Colima and the Docker command line, then start Colima; otherwise instructions, never `sudo`. The workspace
card shows the exact commands first and runs nothing until the button is pressed; `POST /api/docker/setup` refuses an
action that is not the one on offer now. The work runs in the background with phases and output, and finishes when
`docker version` answers. The card is on the welcome page, the project page and a check that failed because of
Docker. `adopt_runtime_env` at process start finds Colima's socket and Homebrew's folder, so the next check after an
install can use it. Limits: Deferred D38.

## 35. A plain web application is run, not only imported (13 October 2026)

Before this change a project with no Compose file and no Dockerfile (a NestJS + Prisma service, say) had its routes
imported but never run: the planner's inferred environment holds only backing services (Postgres from the Prisma
client), so `workload::import_with` found no application service and recorded the gap "the application runs outside
the planned environment". `geo inspect` already knew everything needed to run it.

**Design.** The same inference that writes a Compose model for a Dockerfile project now writes one for a module that
has a `launch` target, a port its source listens on and routes the importer can read
([webapp.rs](../adapters/discovery/infer/src/webapp.rs), wired into `geo_infer::infer`; the host fills
`Project.web_apps` in `web_apps()` of [infer.rs](../crates/geo-host/src/infer.rs) from the graph, the plan's backing
services and bindings). Nothing is written into the project: `compose.yaml` and `<service>.webapp.Dockerfile` live in the
generated declarations directory in the home, like every other inferred file.

- The image is `FROM <toolchain image>` (the one the tests run in), `COPY . .`, then the install and generate commands
  discovery found, as `RUN` steps (the build is the prepare phase, the only one with a network). Generators get the
  bindings inline (Prisma's config needs `DATABASE_URL`).
- The Compose model has the backing services as the planner chose them (image, test credentials), the application with the
  bindings (`DATABASE_URL`) and `PORT`, `depends_on` them, and a command that applies the migrate then seed commands and
  `exec`s the launch command. Its healthcheck connects to the port with the toolchain's own runtime (node or python;
  other runtimes are not synthesized yet), so provisioning waits until the app serves.
- Every fact has a source (`module_targets`, `source_code`) and `likely` confidence, listed in the onboarding report.
- Only when the project has no Compose file and no Dockerfile and no agent virtual service applies: the Dockerfile and
  Action paths are unchanged, and `geo run` is unchanged (it plans without declarations and drops application services).
- `.git` and ignored files (`node_modules`) stay out of the build context because the snapshot is `git ls-files` of
  tracked and untracked-but-not-ignored files.

**Reset.** Migrations and the seed run when the application starts, after the database template snapshot, so the state they
leave (migration timestamps, generated ids) is not the same twice. `workload::provision` turns on the determinism check
for environments that contain a `*.webapp.Dockerfile` service; the database is then reset by recreation, as the
check's result says, and each trial starts from a freshly migrated and seeded database. The application's ready timeout
is raised to 300 s there (compile, migrate and seed happen inside its start).

**Workload commands.** `geo workload import` and `geo workload run` now use the inferred declarations
(`workload::effective_declarations`), as `geo ci`, explore and readiness already did.

**Importer.** NestJS `enableVersioning({ type: VersioningType.URI, defaultVersion })` puts `/v<version>` between the global
prefix and the controller path ([routes.rs](../crates/geo-workloads/src/import/routes.rs)); without it every route of the
live app answered 404.

Limits: the runtime must be node or python (a port check needs the toolchain's runtime); a controller's own `version`
option is not followed; one database per run; the application is restarted for every trial. Tests:
`webapp::tests::*` in geo-infer, `nest_uri_versioning_*` in geo-workloads.

## 36. Assessment certificates

Plan section 10.1 (work package C1): the versioned contract for an assessment certificate, its validation and its
examples. Decision record: [ADR-0036](adr/0036-assessment-certificates.md). Evidence: the R1 cases in
[assessments.toml](../qualification/cases/assessments.toml). Generation, storage, explanation, export, verification
and status (C2 and C3) follow below under "Reports from finished checks"
([ADR-0046](adr/0046-assessment-generation-and-verification.md)); post-quantum signing (C4) and the public registry
(W3) are other streams' work ([Deferred D39](Deferred.md#d39--assessment-certificate-limits)).

**The record.** A `SystemAssessment` is `{ id, manifest, signatures }`. The `AssessmentManifest` says who issued it and
when (`AssessmentIssuer`, `issued_ms`, the assessed window), what was assessed (`AssessmentSubject`: a
`ProjectRevision` or a build digest, the environment digest, configuration and dependency digests, models with
`AssessmentModelPrecision`, and the declared `AssessmentControlBoundary`), under which rules (`AssessmentRule`: the
existing `RuleVersion`, a readable statement and preconditions, required or not, owner, the existing `RuleBinding`s
for explore, guard and prove, `Review`s and `AssessmentException`s), how (`AssessmentMethod`: kind, versions,
inputs, seeds, `SearchStrategy`, `SearchBudget`, `SearchReach`, sampling, observed conditions, termination and what
was never reached), with what result (one `AssessmentFinding` per rule: outcome, witnesses, evidence, unknowns,
exclusions, assumptions, fidelity, replay result and `AssessmentAction`s with attempt and confirmed effect apart), on
what evidence (`AssessmentEvidenceItem`: digest, required or optional, privacy, payload state, redactions, location,
ledger link), what is claimed (`AssessmentClaim`: kind, statement, review and independence, conditions, expiry,
dependencies, invalidation triggers), the conservative `AssessmentSummary` and the `AssessmentVerificationRef`
(policy, required suites, status hints). The schema block is "C1 assessment certificates" at the end of
`contracts/schemas/core.toml`.

**Identity.** `id = "assessment:" + hex(sha256("geo-assessment/1\n" || canonical manifest bytes))`. The signatures are
outside the hash and the verification policy is inside it. Rust (`geo_contracts::assessment::assessment_id`),
TypeScript (`assessmentId`) and Python (`assessment_id`) derive the same ids for the shared vectors.

**Three axes.** The outcome per rule is in the manifest. Integrity (`AssessmentIntegrity`) and applicability
(`AssessmentApplicability`, which adds `withdrawn` to the plan's list) are judged by a reader and recorded side by
side in `AssessmentStanding`; there is no field that combines them. Status changes are append-only
`AssessmentStatusEvent`s (`issued`, `superseded`, `invalidated`, `withdrawn`), hash-linked per assessment; key
revocation and expiry are not status changes.

**Validation** (`crates/geo-contracts/src/assessment.rs`):

- `decode_assessment(bytes)` refuses an unknown `manifest.schema` before strict decoding (`unsupported_schema_version`,
  so a newer manifest with new fields is not reported as an unknown field), decodes with the shared error classes,
  then runs `validate`.
- `problems(&a)` lists every problem with a code: the id does not match; `proved_for_declared_model` without a formal
  model check of a declared model; a `formal_model_result` claim without such a finding; a stored summary that differs
  from `summarize`; a rule digest that does not match its meaning; a finding or binding that pins another digest; a
  rule without a finding, or a finding for an undeclared rule; citations of undeclared evidence or methods; a definite
  outcome for a rule the method left unexercised or whose binding in the method's mode is unsupported; an action that
  was held yet has an effect, or was sent yet "not executed"; a subject with neither revision nor build; a bounded
  exploration without a budget; inconsistent derivation and out-of-order times.
- `summarize(&m)`: a found violation is never hidden; a required rule that is unknown or not exercised, or a deleted
  required evidence payload, keeps the summary at `unknown_or_incomplete`; proof only when every required rule was
  proved for its declared model. `outcome_of_verdicts` maps rule-check verdicts over trials (`not_applicable` is an
  exclusion, not an outcome).
- `check_bindings(&m, &Expected)` names each subject revision, build, environment, configuration, dependency, rule or
  evidence binding that differs from what the reader expects (it says nothing about integrity).
- `signature_message` (the bytes a signature covers) and `status_event_hash` fix those formats for C3 and C4; nothing
  signs or verifies yet.

**Vectors and the example.** `contracts/fixtures/assessment/` has five synthetic manifests (`valid-mixed`: a
violation, no violation observed and an optional rule not exercised, with two placeholder signature entries, one of an
unknown suite; `valid-incomplete`: a required rule unknown and a required trial record deleted; `valid-unsigned`: no
violation observed for the required rules, an optional rule unknown from a runtime incident that could not be
reconstructed, an authorized exception, and checkpoint and anchor evidence with ledger links; `valid-redacted-derivative`,
a separately identified redacted copy of it; and `valid-formal-model`, the only one allowed to say proved), the
approved example and `vectors.json` (8 codec positives, 17 codec negatives, 3 schema refusals, 33 validation refusals
that together exercise every problem code, and 9 binding checks). Malformed vectors are written as edits of a valid
file (`set`, `remove` or `append` at a JSON pointer), each with one defect where the code allows it. `example-refund-agent.json` is built from the
real refund-agent sample (`qualification/applications/r4/refund-agent`): its rule versions and bindings are exactly
what the rule pipeline builds from `.geometer/rules.toml` (checked by `crates/geo-rules/tests/assessment_example.rs`),
its revision and configuration digests are the sample's real bytes at commit 4e36eea, and it cites copies (in
`contracts/fixtures/assessment/evidence/`, because `geo-qual prune` may remove the originals) of the committed
R4-explore-cli and R4-agent-live qualification run records and the sample's `rules.toml`. The cited runs were made on the GCP runner from commits that are not in this repository's history (67a444be,
ea10cbfb); the sample's files last changed before them (1480bc5, 28 September), so the example assumes, and says, that
they are the same files as at 4e36eea. It is marked `example`, unsigned, with the model as a stand-in and the tools
simulated; its outcomes are a violation of `refund-at-most-once`, an unknown result for `mail-to-customers-only`
(nothing cited shows an email) and `large-refunds-need-approval` not exercised (both tasks refund 10.00), so the summary
is `violation_found` with two required rules unresolved. The fixtures are regenerated with
`python3 -I tools/assessment_fixtures.py`, which uses the generated Python codec for canonical bytes.

**For the public viewer (W3).** Import the generated types from `@geometer/contracts` (`SystemAssessment`,
`AssessmentManifest`, `AssessmentStanding`, the enums with their `...Values` arrays). u64 fields are `bigint`; optional
fields are absent. `decodeAssessment` checks the schema version and the id only, so a page must not present a manifest
as verified because it decoded.

Tests: `crates/geo-contracts/tests/assessment.rs`, `contracts/ts/test/assessment.test.ts`,
`contracts/python/tests/test_assessment.py`, `crates/geo-rules/tests/assessment_example.rs`.

## 37. Reliable evidence (M6)

Plan item M6 (sections 9.1 and 9.3). Decisions are in [ADR-0037](adr/0037-reliable-evidence.md), limits in
[Deferred D40](Deferred.md#d40--reliable-evidence-limits-m6), cases in
[evidence.toml](../qualification/cases/evidence.toml) (gate R16; measured costs under R13). It closes or narrows the D24
gaps on durable appends, encryption at rest, key custody, access, retention, anchors kept elsewhere, history-dependent
incidents and the `otel_like` export. It adopts the competitor ask for traces that Phoenix and Langfuse users can read:
a standard OTLP/JSON export, validated with an OpenTelemetry Collector. Everything here is the repository's own testing
on one machine (`live_owned`), not independent evidence.

**Durable appends.** [ledger.rs](../crates/geo-evidence/src/ledger.rs) `append` retries a storage failure with backoff
(`RetryPolicy`: 4 attempts, 5 to 80 ms). If all fail, the caller gets the error and a gap is owed. It is kept in memory
and in the tenant's `pending-gaps.jsonl`, and the next append that succeeds writes an `AppendFailed` gap entry before
anything else (subject, kind, record type, attempts, error, whether a payload was lost). Further rules:
- A failed write is cut back to its previous length, so no half line remains.
- A line torn by a crash (no final newline) is cut on the next append and recorded as `TornWrite`.
- A failed entry's payload file is removed.
- The verifier reports the gap entries as `incomplete`, at their sequence.
- A failure that loses both the process and its journal leaves nothing behind and is not detectable (D40).
- The Guard's recorder and the host's `note` use `append` unchanged. Their appends are now retried and their failures
  visible, instead of being dropped silently.
- An append decodes only the last line of the last segment and reads only the checkpoints added since it last looked. It
  no longer re-reads a segment and every checkpoint.

**Payloads encrypted at rest.** [vault.rs](../crates/geo-evidence/src/vault.rs): a separate control from redaction.
Redaction decides what is kept; encryption decides who can read what is kept.
- Each payload document (`{salt, data}`) is sealed with XChaCha20-Poly1305 under the tenant's current data key. A new key
  starts every `data_key_rotate_days` (default 30).
- The associated data is `geo-payload/1`, tenant, sequence and commitment: a payload file moved onto another entry or
  tenant does not open.
- Data keys exist on disk only wrapped by the ledger's key-encryption key (`vault/dek-*.json`); the key-encryption key
  lives in custody.

The states a person can see (`PayloadView.locked`):
- opened;
- locked because the key-encryption key is not on this machine (recording continues under a new key, and restoring the
  old key opens the old payloads again);
- destroyed on purpose (crypto-shredding, with a tombstone);
- data key lost with nothing recording why;
- does not open (altered, moved or wrong key).

Further rules:
- `shred_tenant_payloads` destroys every data key of a tenant and deletes the files, so a copy of a payload file kept
  elsewhere cannot be opened. One `PayloadsShredded` tombstone lists them; the entries still verify, and geo-verify
  counts them as unavailable.
- Redacted views are sealed too.
- Payloads written before encryption stay readable and are sealed once by upkeep.
- A payload that cannot be sealed is not written in the clear: the entry is kept and its payload says it was not kept.

**Key custody.** [custody.rs](../crates/geo-evidence/src/custody.rs): the signing seeds and key-encryption keys sit
behind `SecretStore`.
- `FileStore` (default): 0600 hex files, with the same `keys/key-<hex>.secret` names as before, so existing ledgers keep
  working.
- `KeychainStore` (macOS login Keychain, service `dev.geometer.evidence`, account `<ledger id>/<name>`): an opt-in, chosen
  with `custody.json` or `GEO_EVIDENCE_KEY_STORE=keychain`. A Guard runs headless and must not wait on a prompt.
- `MemoryStore`: tests (no test touches the real Keychain).
- `geo prove keys store keychain|file` moves every secret, checking each copy before deleting the original.
- The signing key is replaced on a schedule (`signing_rotate_days`, default 90). The rotate event is signed by the old
  and the new key as before, so older anchors stay valid. Revocation is unchanged.

**Reader access.** [access.rs](../crates/geo-evidence/src/access.rs): an admin and an export-only reader.
- A token `geo-ev-<id>.<secret>` is shown once. The ledger keeps a salted SHA-256 of the secret, the tenants it covers,
  an optional expiry and a revocation time.
- `Ledger::authenticate` gives `Access::Grant`. Export, payload reads, deletion, shredding, publication of copies, keys and
  access management each check the action and the tenant first.
- Wrong, unknown and malformed tokens get one answer. Expired and revoked tokens are refused.
- The admin's own token is made on first use and kept in custody.
- CLI: `geo prove access add-reader --tenant T [--days N]`, `list`, `revoke`; `geo prove export --token-file F` (or
  `GEO_EVIDENCE_TOKEN`).
- Code that holds the ledger in process keeps using `Access::Operator` or `Access::Tenant`.

What the roles do not do: someone who can read the ledger directory directly bypasses them. Payload encryption, with the
key in custody, is what protects payloads from that person (most strongly with the Keychain).

**Retention.** [policy.rs](../crates/geo-evidence/src/policy.rs), [retention.rs](../crates/geo-evidence/src/retention.rs),
[maintain.rs](../crates/geo-evidence/src/maintain.rs). `policy.json` has separate sections for payloads, entries, keys
and copies. The defaults delete nothing, rotate keys, archive all but the newest 8 segments, and keep no copies until a
place is chosen.
- **Payloads:** past `max_age_days`, and the oldest beyond `max_bytes`, are deleted with one `PayloadsRetention`
  tombstone. A data key with nothing left under it is destroyed.
- **Archival:** segments beyond the newest N move to `archive/`, with a manifest line (range, last hash, file digest) and
  a `SegmentArchived` entry. Archived segments stay in every scan, export and verification, and an edit inside the
  archive is caught.
- **Removal:** archived history past `archived_max_age_days` is removed with a `RetentionRemoved` gap entry and a line
  in `retention.jsonl`.
  - A scan reports a `retention` gap, not a loss.
  - An export starts after the removed range, with `base_prev` set to the recorded hash, and carries the gap.
  - geo-verify accepts `retention` as a declared gap kind and reports `retention_removed`, so the pack is `incomplete`
    with what remains still tied to a newer anchor. An anchor saved before the removal no longer verifies.
- **Upkeep:** the rotation schedule, sealing older payloads once, retention and archival. It runs at most hourly after
  an append that signed a checkpoint, after the lock is released, and never fails the append. `geo prove maintain` runs
  it now; `geo prove retention --payload-days N --payload-mb M --archived-days D` sets the limits.

**Measured costs** (case R13-evidence-costs, one run on this machine, macOS arm64, release build, 20,000 entries with
an encrypted payload on every fourth):

| Operation | Measured |
| --- | --- |
| Append, mean | 6.6 ms |
| Append, p50 | 5.0 ms |
| Append, p99 | 18 ms |
| Full scan | 0.13 s |
| Export pack | 0.11 s |
| Verification | 0.12 s |
| Reading the head | 0.25 ms |
| One upkeep round (archiving 32 segments) | 0.37 s |
| Reading one payload (it scans for tombstones) | 91 ms |
| Size on disk | 709 bytes per entry |

The append is dominated by the per-append sync to disk. Status and export still read the whole record: at these volumes
that is a fraction of a second, and a partial check would change what "matches your saved copy" means (D40).

**Copies kept in a second place.** [anchors.rs](../crates/geo-evidence/src/anchors.rs).
- `Ledger::set_anchor_dir` (admin only) sets `anchors.dir`. A place inside the ledger root or the Geometer home is
  refused: it would change together with the record. The folder must be writable.
- Every checkpoint (each `checkpoint_every` entries, and on export) is copied there as
  `<dir>/<ledger id>/<tenant>/anchor-<seq>.json` and `latest.json`. The copy is made after the lock is released; a
  failure is remembered in `anchor-copy.json` and never stops recording.
- `kept_copies` reports the kept anchors and whether they are out of date (`stale_after_hours`, default a week, or
  `stale_after_entries`, default 500). It also reports whether the record ends before what was kept, with no recorded
  loss explaining it: truncation relative to retained coverage, found even when the checkpoints beside the ledger were
  removed too.
- The host sets one place for every record under the home (`geo prove copies <dir>`, or "Keep copies here" on the Prove
  screen, `POST /api/prove/copies`). It applies the place to Guards started later and writes a first copy of each record
  at once.
- Status compares each record with every kept copy and the last exported anchor. Its `reminders` cover: no place chosen,
  copies out of date, a copy that failed, a record cut short.
- `ExternalAnchor` is the interface for an outside anchoring service. Only the local `DirectoryAnchor` exists; nothing
  sends a hash off the machine.
- No RFC 3161 client: no maintained crate (ADR-0037).

**History-aware incident import.** [prove.rs](../crates/geo-host/src/prove.rs) `incident_import`. A call the Guard
refused, or would refuse, under an at-most-once rule has no per-call evaluation that flags it. Before M6 it was blocked
for want of a rule.
- The import now finds the rule in the recorded policy and the earlier calls of the same action in the Guard's own
  record. It matches them as the Guard does: the intent contract's key fields, read from the retained arguments.
- It records each earlier call's dispatch and effect, cites them in the new optional `IncidentImport.history` and in the
  import entry, and lists them among the prerequisites.
- The rule check is a property replay over the imported calls, for example "the provider confirmed 1 earlier call of the
  same action, and this repeat was sent too". Nothing runs.
- A runnable repeat is classified a simulation, because the case runs with a lost reply injected so the agent retries.
  It is never a reenactment.
- No earlier call in the record, earlier arguments that are deleted, shredded or locked, or no intent contract: each is
  named as missing and the import becomes a property replay.

**OTLP/JSON export.** [export.rs](../crates/geo-evidence/src/export.rs) `otlp` (the `.trace.json` file of every export).
- It is an `ExportTraceServiceRequest` in OTLP's JSON encoding, with schema URL 1.44.0.
- One trace and one span per action; each ledger entry is a span event (`geometer.seq`, `geometer.kind`,
  `geometer.entry_hash`).
- A Guard decision's span is `execute_tool {tool}` (kind internal) with `gen_ai.operation.name = execute_tool` and
  `gen_ai.tool.name`. These are the GenAI conventions, which have moved to open-telemetry/semantic-conventions-genai: no
  release yet, read at commit f3c6d0c, Development status.
- A provider's non-2xx answer sets `error.type` to the status and the span status to error.
- Other records are plain internal spans: nothing is labelled GenAI that is not a tool call.
- Call arguments are never exported (the opt-in `gen_ai.tool.call.arguments` is not set).
- Case R16-otlp-collector posts an export to `otel/opentelemetry-collector-contrib:0.163.1` (OTLP/HTTP receiver, file
  exporter) and checks the following: HTTP 200; a malformed body refused with 400; the file exporter re-emits every span
  id, one event per entry, the GenAI attributes on tool calls only, and the error on the refused call.

That is one collector version accepting one export's format. It is not a test of Phoenix, Langfuse or any other product.

**geo-verify changes (minimal, additive).** A tombstone's `of_seqs` list counts as unavailable payloads. `retention` is
accepted as a declared gap kind, and a `retention_removed` finding makes the pack `incomplete`. No dependency changed.

**Tests.** `cargo test -p geo-evidence --test reliable` (25 tests), `--test prove` (14),
`cargo test -p geo-host --test prove` (7), the Prove screen tests in `apps/web/src/screens.test.tsx`, the contract
vectors (an `IncidentImport` with history and two malformed ones), `--test measure` (ignored; release) and
`--test otlp_live` (ignored; Docker).

## 38. Signature suites and the hybrid profile (C4)

Plan item C4 (section 10.4). Decisions, the implementation choice and its evaluation are in
[ADR-0038](adr/0038-post-quantum-signature-profile.md), limits in
[Deferred D41](Deferred.md#d41--signature-suite-limits-c4), cases in [pq.toml](../qualification/cases/pq.toml) (gate
R16). This is not PQ migration assurance for customers, and no external cryptographic review has happened (blocked on
the owner). Nothing in the product says "quantum-safe". The repository's own tests on one machine.

**Suites and profiles.** [suite.rs](../crates/geo-verify/src/suite.rs) in the verifier defines everything that is
checked:
- **Suites:** `geo-ed25519/1`, and `geo-ml-dsa-65/1` (ML-DSA-65 of final FIPS 204 via RustCrypto `ml-dsa` 0.1.1, pure
  interface, empty context).
- **Profiles:** `geo-profile/classical/1` (ed25519), `geo-profile/pq/1` (ML-DSA-65) and `geo-profile/hybrid/1` (both).
  Every suite a profile names must have a valid signature.
- **Signed input:** every suite signature covers `geo-suite-signature/1\n` and the canonical `SuiteSignatureInput`
  (record type, the record's signature-free digest, profile, suite, algorithm, key).
- **Signing side:** [suite.rs](../crates/geo-evidence/src/suite.rs) in geo-evidence holds a 32-byte seed per key in
  custody (ed25519 secret key, or the ML-DSA `xi` seed) and signs ML-DSA hedged, with fresh randomness each time.

**Opting a ledger in.** `geo prove keys profile hybrid` (or `Ledger::set_profile`, admin only) first adds an ML-DSA-65
key, as a `rotate` event with `suite`. It then appends a `profile` event signed by the current key of every suite the old
and the new profile need.

From that key-log position on, each checkpoint is version 2:
- `sig` is empty and `profile` is set;
- `sigs` holds one `SuiteSignature` per required suite, over the digest of `geo-checkpoint/2` and the checkpoint without
  signatures;
- anchors carry `keys` (each signer's public key under its suite) and the key-log head.

A ledger that never opts in writes exactly the old bytes, and a classical pack written before suites existed is kept as a
fixture that still verifies byte for byte.

**What the verifier checks.** `check_key_log` checks each signature under its signer's registered suite. An ed25519
signer keeps the original key-event message. A rotation or revocation must be signed by keys covering the profile in
force. A profile event must be signed under both the old and the new profile, so a classical key alone cannot move a
hybrid log back. `checkpoint_signers` reads the profile from the key log at the checkpoint's position and refuses:

| Refused | Code | Outcome |
| --- | --- | --- |
| A classical checkpoint after the log required more | `downgrade` | invalid |
| A version 2 checkpoint claiming another profile | `profile_mismatch` | invalid |
| A required suite without a valid signature (one signature is never enough) | `missing_signature` | invalid |
| A signature entry whose suite or algorithm differs from its key's registration | `suite_mismatch`, `algorithm_mismatch` | invalid |
| A key the key log does not know, or an anchor whose copy of a key differs from the log's | `key`, `wrong_key` | invalid |
| A version 2 anchor without the key-log head | `key_log` | invalid |
| A suite or profile this verifier does not support | `unsupported_suite`, `unsupported_profile` | unverifiable (unknown, not invalid); checkpoints before it still verify |

`verify_pack_with` adds the verifier's own policy (`geo prove verify --require-profile hybrid`): a record without the
policy's suites is not trusted (`profile_below_policy`, unverifiable). `verify_pack` keeps its signature and default
behaviour.

The standalone binary takes the same flag (19 October): `geo-verify PACK --anchor A --require-profile hybrid` uses
`verify_bytes_with`, and `geo-verify assessment BUNDLE --require-profile hybrid` uses `assessment::verify_with`, which
requires a valid signature by a trusted key for every suite of the profile, whatever the report's own policy names. A
report or pack below the reader's profile exits 3 (not trusted), never 1 (changed): a classical record is weaker, not
forged. An unknown profile name exits 64. `crates/geo-verify/tests/cli.rs` runs the binary on packs and anchors
written by `geo-evidence`'s `write_profile_fixtures` and on classical and hybrid assessment bundles.

**Keys.** There is a current key per suite. `rotate_suite`, `revoke` and `recover_suite` work for every suite, and the
scheduled rotation (§37) rotates each due suite. A compromised key distrusts what it signed unless a kept anchor pins
it; a recovered key is unchained and reported as such. `Keys::signing_key()` still means the current ed25519 key, so a
plain ed25519 sign (such as the Certificates stream's `Keys::sign`) is unaffected. `Keys::sign_suites(suites, message)`
is the entry point for any signed record: the caller builds each suite's domain-separated message and gets entries in
the shape of C1's `AssessmentSignature`.

**Assessments.** Assessment verification (C3) dispatches suites in one function, `verify_suite` in geo-verify
`assessment.rs`, which now has an ML-DSA-65 arm. A key the issuer's key log rotates to is trusted under the suite the log
records for it. With a manifest requiring both suites, the following holds
([assessment_pq.rs](../crates/geo-verify/tests/assessment_pq.rs)):
- a hybrid assessment with both signatures verifies;
- a PQ-only assessment with one ML-DSA signature verifies;
- either signature missing is invalid;
- lowering the required suites is invalid (it changes the assessment id, and re-deriving the id breaks every
  signature);
- a relabelled or damaged ML-DSA signature is refused.

A test in [pq.rs](../crates/geo-evidence/tests/pq.rs) signs C1's own `signature_message` with `Keys::sign_suites` and
verifies each entry.

**Choosing the profile at issuance (19 October).** `geo assessment create --profile classical|hybrid`, and in the
workspace the Create report box "Also sign with the newer post-quantum method (larger file)", choose how a report is
signed. Classical (ed25519) stays the default.
- **Policy before assembly.** The profile is inside the report's id, so the host decides it first: policy
  `geo-assessment-policy/local-hybrid/1` with both suites required, and both key ids listed as the issuer's.
- **Signing.** It signs with `Keys::sign_suites`, so key custody stays in geo-evidence.
- **The second key.** A computer without an ML-DSA-65 key gets one first, from `rotate_suite`: a key-log event signed
  by the current ed25519 key, so a reader who trusts that key and the key log trusts the new one too. This does not
  change the profile that the evidence record requires (`set_profile` is not called).
- **Failure.** If the second key cannot be made, issuance fails. It never falls back to a weaker report.
- **Redacted copies** are signed under the same suites as their original.
- **Keys for readers.** Key hints and this computer's own check include both keys. An export of a hybrid report adds
  `issuer-key-ml-dsa-65.json`.
- **Unchanged.** A check that already has a report keeps it, whatever profile is asked for. Status records stay
  ed25519.

Tests:
- `crates/geo-host/tests/assessment.rs`: a hybrid report verifies here, from its export with both key files, and as a
  redacted copy; the ed25519 key alone is not enough; a reader requiring hybrid refuses a classical report (exit 3,
  unverifiable).
- `apps/cli/tests/assessment_cli.rs`: the same end to end through `geo assessment create --profile` and the standalone
  `geo-verify assessment --require-profile hybrid`, which trusts the second key through the key log.

Re-signing an old head gives a new checkpoint carrying today's key-log position and time. It vouches for the head from
now on. It does not make an old checkpoint by a compromised key trusted again, and does not prove when entries were
written.

**Interoperation.** Old packs verify under the new verifier. A verifier built before this change refuses packs with
version 2 checkpoints or suite-bearing key events: unknown fields and the `profile` kind are rejected, so it fails
closed. Verifiers must be updated before a ledger is switched.

**Vectors and tests.** These are listed with their results in pq.toml.
- A 10-case NIST ACVP subset (usnistgov/ACVP-Server at 975de31, NIST notice in
  [LICENSE-NIST.txt](../crates/geo-verify/tests/fixtures/acvp/LICENSE-NIST.txt)):
  - seven ML-DSA-65 sigVer cases of the external, pure interface, run through the verifier's own primitive;
  - three keyGen cases, run through the signing side (seed to public key).
- [suites.rs](../crates/geo-verify/tests/suites.rs) and [pq.rs](../crates/geo-evidence/tests/pq.rs) cover malformed and
  mislabelled signatures, wrong keys, stripping and relabelling, downgrade by checkpoint and by profile event,
  unsupported suites and profiles, the hybrid key lifecycle and re-signing.

**Measured costs** (case R16-pq-costs, one release-build run on this machine, macOS arm64):

| | ed25519 | ML-DSA-65 |
| --- | --- | --- |
| Sign (hedged for ML-DSA), per signature | 29 µs | 403 µs |
| Verify, per signature | 72 µs | 102 µs |
| Public key | 32 bytes | 1,952 bytes |
| Signature | 64 bytes | 3,309 bytes |

At 10,000 entries (313 checkpoints):

| | Classical | Hybrid |
| --- | --- | --- |
| Pack | 3.25 MB | 4.74 MB (+46%) |
| Anchor | 590 bytes | 9.5 KB |
| Key log | 560 bytes | 19 KB |
| Verification | 0.05 s | 0.08 s |
| Appending all entries | 48.6 s | 52.0 s |

Appending is dominated by the per-append sync to disk; the ML-DSA signature is made once per checkpoint.

### Reports from finished checks (C2 and C3, 17 October 2026)

Plan sections 10.2 and 10.3; decision record [ADR-0046](adr/0046-assessment-generation-and-verification.md); evidence
the R10 and R16 cases in [assessments.toml](../qualification/cases/assessments.toml) (gate R10 for generation, CLI,
workspace and CI; gate R16 for verification and status); limits in
[Deferred D39](Deferred.md#d39--assessment-certificate-limits). Adopts the Confident AI idea from the competitor
landscape: the report is a durable release-gate artifact that CI writes next to its JUnit file.

**From a check to a report.** `geo_host::assessment::create(home, check)` turns one finished check into a signed
`SystemAssessment`. It reads only what the check recorded. Explore's report now keeps the exact rule versions with
their bindings (`rules::explore_rules_bound`), what stood behind each tool and model, the discovered revision and the
declaration files' digests, so a report never re-reads files that may have changed. Only rules a person accepted are
assessed (suggested ones are counted in the notes). Per rule, the outcome is `outcome_of_verdicts` over the runs
that ended validly; the finding cites the explore record, and for a violation the problem record (the
counterexample), its run record and observations, its replay and shortened run when they exist, any Check my fix run
for it and the evidence-ledger entry of the exploration (the runtime record, with its `EvidenceLink`). The provider
receipts of the run that showed the violation become the finding's actions (attempt and confirmed effect apart).
Unknown and broken runs, a reached time limit and rules that do not apply become unknowns and exclusions; stand-in
models and test copies of tools become conditions and assumptions. Every free-text field is scrubbed of
secret-looking text before the id is computed (`assessment::secrets`); provenance (`AssessmentProvenance`, outside the
manifest) records the check, the inputs' digests, what was incomplete and what was removed, described and never
quoted. A running check, a check of another project, a check without agent tasks, or one whose exploration record
retention has removed is refused with a plain reason.

**Issuing.** Under `<home>/assessments.lock`: assemble, sign (this computer's Prove key through `Keys::sign`; the
policy `geo-assessment-policy/local-ed25519/1` requires `geo-ed25519/1`, or the report is unsigned under
`.../unsigned-local/1` and says why), validate, publish every object, then one transaction (`Store::commit_records`)
writes the references, the index row, the signed `issued` event and the previous version's `superseded` event. A
failure before the transaction lists nothing. One report per check, so creating again returns it; a later check of
the same revision and rules is version 2 and replaces version 1 without touching its results. The index rows
(`assessments`), status events (`assessment-status`), renewals (`assessment-renewals`) and deleted-evidence records
(`assessment-forgotten`) are host records in the existing store; the store format did not change.

**Reading it.** The HTML and Markdown pages are rendered once from the manifest and stored, byte for byte
reproducible (`assessment::render`): the rules first, then what the check found rule by rule, the overall result,
assumptions and limits, how to reproduce (with the replay and fix-check commands and links to the counterexample,
the runtime record and fix checks), what was assessed, how, the evidence and how to check the report. Everything from
the manifest is escaped; links go only into the bundle's `evidence/` folder; the page has no script and forbids
loading anything, so it reads offline without Geometer's website or a subscription. It never says the report is
verified or current. The workspace offers it only as a download with a sandboxing policy.

**Surfaces.** The CLI (`geo assessment create | list | show | export | verify | status | withdraw | invalidate |
forget | renew | key`), the workspace's "Assessment reports" screen (Create report, Export, Export a copy to share
publicly, Download the report page, Check a report) and Desktop (the same web app over the same host) call the same
functions; `geo ci --assessment DIR` creates the check's report, exports it and prints its id (a requested report
that cannot be written turns exit 0 into 3). Each report shows three answers in plain words and never one badge:
"What the check found, rule by rule", "Is this report unchanged since it was signed?" and "Does it still apply to the
current code and settings?", followed by what was not reached and what is unknown.

**Export.** A folder (never in the project, nothing committed): `bundle.json`, `assessment.json`, `report.html`,
`report.md`, `evidence/`, `status.json` (signed, as of the export), `issuer-key.json` and `issuer-key-log.jsonl`
(hints) and a README. Private evidence stays home unless the owner asks; a file that looks like it holds a secret is
withheld either way; every withheld item is listed with why. A public copy is a separate redacted derivative with its
own id and `derived_from`; the original never changes. Exporting it records the person's `publish_assessment` decision
(M4, `crate::decisions`); nothing is sent anywhere.

**Checking it.** `geo_verify::assessment::verify` (and `geo-verify assessment`, the same library) reports eleven
checks apart: canonical form, content id, validation, signatures, subject binding, rule binding, evidence digests,
required payloads, anchor coverage, status and expiry. Integrity is `verified_against_trusted_inputs` only with
signatures that the policy requires, made by keys the reader supplied (or reached by rotation through a key log the
reader supplied); keys in the bundle are never used. Applicability is current only with recent signed status (an
`AssessmentStatusStatement` within the reader's maximum age, one day by default) or status read from the reader's own
store; withdrawn, superseded and invalidated are definitive at any age; a different subject or rule set than the
reader expects is invalidated. Anchor coverage ties cited ledger entries to anchors through `verify_pack` on an
evidence pack the reader supplies. The result, an `AssessmentVerification`, names the status source and anchors it
used and says what verification does not show.

**Lifecycle.** Withdrawal, invalidation, supersession and issuance are signed, hash-linked events; deleting evidence
records the deletion (and, for required evidence, an `invalidated (evidence_deleted)` event) and the report keeps
citing its digest; a changed project is seen at read time. Renewal (`geo assessment renew`) keeps today's
verification, a fresh signed status and an anchor of the evidence ledger in a signed `AssessmentRenewal`, and is
refused for a report that does not verify now. Online status lookup is the `StatusSource` trait; only the local store
implements it.

Tests: `crates/geo-host/tests/assessment.rs` (with the synthetic finished check in
`crates/geo-host/tests/support/assessment_fixture.rs`), `crates/geo-verify/tests/assessment.rs`,
`apps/cli/tests/assessment_cli.rs`, `crates/geo-artifacts` (`commit_records`), `crates/geo-contracts/tests/assessment.rs`
and the workspace screen tests.

## 39. Provider-qualified Guard controls (M3)

Plan package M3 (plan 9.1 and 9.3), gate R15. Decisions are in
[ADR-0039](adr/0039-provider-qualified-guard-controls.md); limits are in
[Deferred D42](Deferred.md#d42--provider-qualified-guard-control-limits-m3); evidence is
[guard-provider.toml](../qualification/cases/guard-provider.toml). It closes, for one refund operation, the
"provider semantics not qualified", "TLS" and "tool schema drift is not detected" items of
[D23](Deferred.md#d23--guard-limits-r15) and the matching R15 ledger gaps, and adopts two competitor ideas: the
MintMCP-style tool-change ("rug pull") policy and Bifrost-style default-deny for unlisted tools. It is qualified
against a **stand-in** provider written for these tests, not against a real provider: nothing here is evidence about
Stripe or any other provider.

**The stand-in provider.** [tests/standin](../adapters/boundaries/guard/tests/standin/mod.rs) is a stateful payments
provider over HTTPS (the geo-tls test CA, name `payments.standin.test`), modelled on Stripe's public documentation of
refunds, idempotent requests, error handling and webhooks. Every reply carries `X-Standin: not-stripe`. What it
models and what it leaves out are listed in ADR-0039. `stripe-mock` was not used: it is stateless and only echoes the
`Idempotency-Key` header.

**TLS to the provider.** `upstream_tls` in guard.toml: `server_name`, `ca_file` and/or `system_roots`, and `pins`
(`sha256:<hex>` of the certificate's public key; `geo-guard pin <cert.pem>` prints it). [upstream.rs](../adapters/boundaries/guard/src/upstream.rs)
finishes the handshake before writing, so a wrong CA, name or pin is "nothing was sent" (and a declared fail-open
does not forward). `geo guard setup --upstream https://host` writes TLS with the system's roots.

**What a refund's contract declares.** `[tool.operation.receipt]` in tools.toml becomes `ToolContract.receipt` and,
in a Guard bundle, `GuardIntent.receipt`:

```toml
[tool.operation.receipt]
by_identity = "/v1/refunds?payment_intent={payment_intent}&limit=100"
by_id = "/v1/refunds/{effect}"
identity_field = "metadata.refund_request"   # where the provider's record carries the identity
identity_arg = "metadata[refund_request]"    # the call's argument it must equal
status_field = "status"
confirmed = ["succeeded"]
pending = ["pending", "requires_action"]
failed = ["failed", "canceled"]
ambiguous = ["409", "400:idempotency_error"]
page_cursor = "starting_after"
```

Host setup also sets `derive_key` when the provider has an idempotency key, and `key_lifetime_seconds` from
`idempotency_lifetime_seconds`.

**One refund, step by step (enforce).**
1. The call is authenticated and decided as before (section 20). A form-encoded body is read exactly; a repeated
   key or an unreadable body is refused in enforce, never decided as empty.
2. Its intent id comes from the contract's key fields (`metadata[refund_request]`), not from equal arguments.
3. New intent: admitted, and sent with `Idempotency-Key: geo-<intent>-0`, which the Guard derives itself.
4. A 2xx: the intent is `acknowledged` (its `effect` is what the provider's record says, for example `pending`),
   capacity stays held, the reply carries `Guard-Effect: acknowledged`, and evidence records `ProviderAcknowledged`.
5. Confirmation: the background pass (every 30 s, or `geo guard reconcile`) or a verified provider event looks the
   record up by id; `succeeded` makes it `confirmed` (`confirmed_by` `receipt_lookup` or `webhook`, and a
   `ProviderReceipt` entry), `failed` makes it `rejected_without_effect` and releases capacity.
6. A lost reply (or a crash): the intent is `outcome_unknown`. The next call, the background pass or an event looks
   the record up. Found: it is settled from the record and the agent's retry gets the recorded answer. Not found: the
   call is sent again with the same key, only while that key is inside the provider's declared retention less a
   margin; after it the Guard holds the call for a person. A person's `did_not_happen` starts a new key.
7. A 409 for a key in use, or a 400 `idempotency_error`, is uncertain: the outcome is unknown until the record shows.

**The eight scenarios** ([provider.rs](../adapters/boundaries/guard/tests/provider.rs)): a lost request (sent again
with the same key, one refund); a lost acknowledgement (found by the background pass on the second page of the
provider's list, confirmed after the provider settles it, the agent's retry answered from the record); duplicate
delivery (the agent's repeat and events delivered twice, newest first and late, all settled from a lookup by id; a
forged and a stale event refused; an event for a refund made directly at the provider reported); concurrent requests
(eight from two agents through two replicas: one execution; a key already in use elsewhere gives a 409 the Guard
reads as uncertain); a changed amount under the same intent (refused before the provider, also while the first is
uncertain); an approval that would lapse before the provider could answer (not used), a slow commit after the
approval expired (reported), and a lost request after the approval was used (a fresh approval needed, the record
asked first); a crash before the send and after the provider's commit (the real `geo-guard` binary with test-only
abort hooks, recovered from the record); an expired key (never reused: the record is asked, or a person decides, then
a new key). Each test is the implementer's own, against the implementer's stand-in.

**Tool-definition pins.** [pins.rs](../adapters/boundaries/guard/src/pins.rs): each MCP tool's name, title,
description, schemas and annotations from `tools/list` (JSON or SSE) and each HTTP operation's ToolContract digest
(`PolicyBundle.contract_pins`, set by host setup) are pinned. A change holds that tool's calls (a would-hold while
watching) until a person accepts it or keeps refusing it: `geo guard tools`, `geo guard tool-review <name>
--accept|--reject`, `POST /admin/tool-pins/review`, or the "Tools that changed" card on the Guard screen. The first
sighting is "seen, not reviewed yet". A list the Guard cannot read holds MCP calls.

**Unlisted tools.** `unlisted_tools = "deny"` (written by new setups) refuses, in every mode, a route or MCP tool the
policy does not list and every MCP method other than `initialize`, `ping`, notifications and `tools/list`. Without
it, configurations behave as before.

**Workspace and CLI.** The Guard screen shows calls a tool accepted but has not confirmed ("Not confirmed yet") and
tools that changed; Help explains both in plain words. CLI: `geo guard tools`, `geo guard tool-review`,
`geo guard reconcile`; `--upstream https://...`.

**Store.** The Guard store now has a schema version (`PRAGMA user_version`, 2 after M3) migrated in one transaction;
a store written by a newer Guard is refused ([store_schema.rs](../adapters/boundaries/guard/tests/store_schema.rs),
section 41 qualifies the rest).

**Optional real provider.** `tools/guard_provider_real.sh` runs `tests/provider_real.rs` (ignored by default) against
Stripe's test mode with `GEO_STRIPE_TEST_KEY=sk_test_...` and `GEO_PROVIDER_REAL_CONFIRM=1`. Without both it prints
why and reports zero tests (unexercised, never a pass); a live key is refused. It was written and type-checked but
never run: it is the owner's to run.

**Tests.** `cargo test -p geo-guard --test tls --test provider --test store_schema --test tool_pins`, the existing
guard tests, `cargo test -p geo-host --test guard` (setup derives keys, pins contracts, refuses unlisted tools; a
changed contract is held and accepted through the host), `cargo test -p geo-cli --test guard_cli`, `cargo test -p
geo-env --test recording_tools`, the contract vectors in three languages, and the web tests.

## 40. Guard review and policy lifecycle (M4)

Plan package M4 (plan 9.1 and 9.3), gates R15 and R10. Decisions are in
[ADR-0040](adr/0040-guard-review-and-policy-lifecycle.md); limits are in
[Deferred D43](Deferred.md#d43--guard-review-and-policy-lifecycle-limits-m4); evidence is
[guard-review.toml](../qualification/cases/guard-review.toml). It closes the "approval channels" item of
[D23](Deferred.md#d23--guard-limits-r15) (approver directory, per-approver authority, escalation) and the per-Guard-only
kill switch, and adopts the Keycard/MintMCP/Payman ideas of per-agent short-lived, revocable credentials and a
per-agent kill switch.

**Who may decide.** Admins operate the Guard; approvers decide held calls and grant exceptions. In guard.toml:

```toml
[[roles]]
id = "desk"
tools = ["payments"]
operations = ["refund"]
rules = ["large-refund-approval"]     # "*" is any rule; an empty list covers nothing
tenants = ["acme"]
max_amount = "200.00"                 # in the rule's own units
amount_unit = "usd"
escalate_after_seconds = 600
escalates_to = "lead"

[[approvers]]
id = "dana"
token_sha256 = "..."                  # or issue one: POST /admin/approvers (shown once)
roles = ["desk"]
```

More are added through the admin port (`/admin/roles`, `/admin/approvers`, `/admin/credentials`), the CLI
(`geo guard approver-add <id> --tool payments --max-amount 80.00`, `approver-remove`, `approvers`) or the Guard screen.
[authority.rs](../adapters/boundaries/guard/src/authority.rs) decides coverage; [review.rs](../adapters/boundaries/guard/src/review.rs)
the rest.

**A held call, step by step.**
1. The hold records the rule that held it and its digest, the exact (redacted) arguments and amount, the policy version,
   and the role it is assigned to: the covering role with the lowest limit (its escalation chain is stored).
2. Only that role's holders may approve or deny it (`POST /admin/approvals/<id>/approve` with an approver credential);
   an admin credential alone is refused with the reason; a role that does not cover the tenant, tool, rule or amount is
   refused with which one.
3. If nobody acts within `escalate_after_seconds`, the background pass moves the request to `escalates_to`, whose
   holders may then act too; the queue marks it escalated. A request no role covers is shown as stuck.
4. When the agent retries, the admission re-checks the approval and, now, its approver: removed, or roles no longer
   covering the call, means the approval is not used.

**The review queue** (`GET /admin/reviews`, `geo guard reviews`, "Waiting for you" on the Guard screen) shows the agent,
what exactly it asked, the amount with its unit, the rule and its version, how long ago the rules were updated, when the
request runs out, who it waits for, whether it was passed on, and whether you may decide it.

**Exceptions.** `POST /admin/exceptions` (approver only), `geo guard exception-grant --tool payments --rule
large-refund-approval --match order_id=o-1 --max-amount 150.00 --hours 24 --reason "..."`: matching calls skip that rule
until it ends or is revoked. Only allowlist and approval rules; never intents, limits, tool holds, stops, unlisted
refusals or fail policies.

**Agents.** `POST /admin/credentials {"kind": "agent", "subject": "agent-py", "ttl_seconds": 3600}` issues a credential
(shown once); `POST /admin/credentials/<id>/revoke` ends one; `POST /admin/agents/<id>/stop` stops one agent's new calls
(`geo guard agent-stop`, `agent-credential`, `credential-revoke`; Stop / Allow on the Guard screen).

**Policy versions.** A bundle may name its `owner` and `effective_from_ms` (`geo_rules::guard::with_owner`); a rollout
before that time is refused, and status shows owner, effective time and expiry.

**Recorded decisions.** [decisions.rs](../crates/geo-host/src/decisions.rs) writes a `LifecycleDecision` for proposing
a rule (by the automated proposer, once per digest), accepting its meaning and turning it on in CI (from
`geo rules review` and from Guard setup, whose question names all three), deploying a production binding
(`geo guard promote --confirm-production`, which also makes the confirming person the named approver) and deciding to
publish an assessment (`geo decisions publish-assessment <id> --confirm`; only the decision). `geo decisions list`
shows them; evidence age is "unknown" when not known.

**Store.** Schema version 3 adds the directory, credentials, agent stops, exceptions and the reviewable fields of an
approval.

**Tests.** `cargo test -p geo-guard --test review` (an admin alone never approves; nobody can with no approver; coverage
and limits in the rule's units; tenant and notification authority; escalation only after its time; a narrowed role or a
removed approver voids an approval at use; exceptions narrow, bounded, authorized, revocable and never waiving the kill
switch; per-agent credentials expire and are revoked one at a time; a per-agent stop at decision and at admission without
fencing others; watching applies exceptions and stops as would-results; effective time and owner; the directory API),
`cargo test -p geo-host --test guard` (decisions recorded per step; production makes the local person the approver;
another person's credential never stored; agent stop and exception through the host), `cargo test -p geo-cli --test
guard_cli`, and the web tests.

## 41. Guard production operations (M5)

Plan package M5, the Guard parts (plan 9.1 and 9.3), gates R15 and R13. Decisions are in
[ADR-0041](adr/0041-guard-production-operations.md); the operating procedure is the
[Guard runbook](guard-runbook.md); limits are in [Deferred D44](Deferred.md#d44--guard-production-operation-limits-m5);
evidence is [guard-ops.toml](../qualification/cases/guard-ops.toml). It closes the D27 items "supervision" and "Guard
state versions" and the D23 items "fail policy scope" (unreachable or corrupt store, a panicking evaluator, clock
rollback and skew, a full disk), "performance and load" (measured, not promised) and the production-deployment
items that can be closed on one machine (supervision and restart, credential rotation, store migration, backup).

**The supported topology is one machine.** One or more `geo-guard` processes on one machine, sharing one store on
its own disk. [topology.rs](../adapters/boundaries/guard/src/topology.rs) reads the store's filesystem type and
refuses a network filesystem in words ("put the store on this machine's own disk"). Two machines are not supported.

**State versions.** The store is at schema 4 (`PRAGMA user_version`: 2 added the M3 tables, 3 the M4 directory, 4
retired credentials), migrated in one transaction on open; a store from before versions (the R15 schema, tested
verbatim) keeps its records; a newer one is refused. guard.toml has `schema = 2`; a file without it is read as
before and `geo-guard migrate-config` records the number, keeps `guard.toml.schema1.bak` and says what changes
("there is no approver", "unlisted tools keep the earlier behaviour"); a newer file is refused. Status shows both.

**When something fails.** Each case follows the policy's declared action for its cause (undeclared is fail-closed):

| Failure | Cause | What happens |
| --- | --- | --- |
| The store cannot be reached | `store_unavailable` | closed: refused; open: forwarded with no decision record, the bypass in the fallback log; hold: refused (a hold needs the store) |
| The store is damaged | (at open) | the Guard does not start: "restore it from a backup" |
| The evaluator panics | `evaluation_failed` | answered at once (closed, open as a recorded bypass, or held for a person), never left to time out |
| The clock went back > 5 s behind what admissions used | `clock_untrusted` | the high-water mark is in the store, so this holds across restarts |
| The provider's clock differs > 5 min | (reported) | recorded and shown in status; its timestamps are not compared with the Guard's deadlines |
| Disk below `min_free_mb` (64 MB) | `ledger_full` | applied before anything is written |

**Rotation without downtime.** `geo guard rotate-admin` issues and checks a new admin credential, saves it, retires
the configured one at once and rewrites guard.toml to name the new one. `geo guard rotate-agent <agent>
--overlap-minutes 15` saves a new agent credential in its token file and retires the old one after the overlap. The
admin port has `/admin/credentials/retire-static` and an `after_seconds` on revocation.

**Backup and restore.** [backup.rs](../adapters/boundaries/guard/src/backup.rs): `geo guard backup --to <dir>` (or
`POST /admin/backup`, or `geo-guard backup` for a stopped Guard) writes a consistent `state.db` (`VACUUM INTO`), the
evidence files (this process's appends held back for the copy), an anchor taken first, the pack up to it and a
manifest of digests, and checks the pack with geo-verify. `geo-guard restore` (stopped Guard) checks every digest,
keeps the current files beside the restored ones, opens the store and verifies the restored ledger against the
backup's anchor. geo-evidence is used as it is.

**Supervision.** [supervise.rs](../adapters/boundaries/guard/src/supervise.rs): `geo-guard supervise --config ...`
(`geo guard start --supervise`) starts the Guard again after it stops unexpectedly, with backoff from 1 s doubling
to 60 s, and records restarts and the last exit in `supervisor.json`; SIGTERM stops both. `geo guard login-item
--confirm` writes a LaunchAgent that runs the supervisor at login (shown and not written without `--confirm`; never
loaded by Geometer). None of this depends on the Desktop app or a website.

**Measured latency.** One run on 18 October 2026, release build, on a MacBook Pro (MacBookPro18,3, Apple M1 Pro, 10 cores, 16 GiB, APFS),
by `cargo run --release -p geo-guard --example guard_bench` (method in its header; raw numbers in
[guard-latency.json](../qualification/perf/guard-latency.json)): an enforcing Guard with an allowlist, a call-bound
approval (not triggered), an at-most-once rule with an intent contract and a spend limit, every call a new intent,
on loopback in front of the payments double.

| | p50 | p95 | p99 | throughput (8 threads) |
| --- | --- | --- | --- | --- |
| Straight to the double | 0.09 ms | 0.13 ms | 0.18 ms | about 21,700 calls/s |
| Through the Guard | 29.0 ms | 35.1 ms | 39.0 ms | about 33 calls/s |

**Guard's own transport (ADR-0052 slices 12-14, 28 October 2026).** The listeners now run on hyper and tokio, and
provider connections are kept alive and reused (`transport = "threads"` or `GEO_GUARD_TRANSPORT=threads` keeps the
earlier server and a connection per call for one release). Decisions still run in `Guard::handle` on a blocking pool;
a call whose agent hangs up after the request was sent settles as an unknown outcome. Slice 13 adds TLS in
(`[listen_tls]`, certificate and key read again when they change), HTTP/2 offered in the handshake in both directions,
optional or required client certificates mapped to agents by `cert_subject`, a client certificate to the provider
(`[upstream_client_cert]`), and a forwarded identity header believed only from `[trusted_front]`. Under `profile =
"production"` an admin port off loopback needs `[listen_tls]`. Slice 14 passes server-sent event replies through as they
are produced (MCP GET and DELETE, `tools/list` read event by event, and a call's own reply unless its operation has an
intent or a limit) and settles the call when the stream ends. One OTLP span per call goes to `otlp_endpoint`. Latency
on the slice-12 change, same bench and machine, one run each (`guard_bench`, release, loopback, 2,000 sequential calls
on new connections): through the Guard p50 23.5 ms and p99 38.0 ms before, 19.0 ms and 30.5 ms after; straight to the
double 0.09 ms and 0.08 ms p50. The saved time is within what run-to-run noise on one laptop could produce, and every
call still makes the same durable writes; read it as "no slower", not as a gain.

These are measurements on this machine, not guarantees. Every call through the Guard makes several durable writes
(the admission transaction and settlement in SQLite with `synchronous=FULL`, and the evidence ledger's appends), and
one process serialises them on one store connection; that is the likely reason for the cost, but it was not profiled.
No TLS, MCP, receipt lookups, replicas, slow providers or long runs were measured (D44). A deployment that needs more
than this needs measurement on its own hardware first.

**Tests.** `cargo test -p geo-guard --test ops_prod --test store_schema --test supervise --lib` (each failure above;
damaged stores; migrations; rotation with overlap; a backup taken while running, a tampered backup refused, a restore
verified; the real binary killed with SIGKILL and started again by the supervisor; network filesystems refused),
`cargo test -p geo-cli --test guard_cli` (rotation, a verified backup and the login item in a temporary HOME through
the CLI), and `cargo run --release -p geo-guard --example guard_bench`.

## 42. In-process tools of framework agents (17 October 2026)

Plan section 7 item 3 and section 9.1 package M1 ("first useful finding"). Decisions are in
[ADR-0042](adr/0042-in-process-tool-observation.md); limits are in
[Deferred D45](Deferred.md#d45--in-process-tool-observation-limits-adr-0042); the gates are R4 (the observation contract)
and R11 (the live framework cells), cases in [inprocess.toml](../qualification/cases/inprocess.toml). This closes the
in-process gap of [Deferred D21](Deferred.md#d21--zero-configuration-onboarding-limits) ("In-process tools of framework
agents") as far as its acceptance asks, with the limits below.

**Before.** An OpenAI Agents SDK or Mastra agent with no Dockerfile onboarded and explored with zero configuration
(section 18). Its tools, though, are functions inside its own process (`@function_tool`, `createTool`), so nothing
reached the tool world. Geometer saw only the model boundary: no operation, no effect, no rule candidate and no finding.

**The hooks** ([adapters/boundaries/inprocess](../adapters/boundaries/inprocess)). The generated `framework.Dockerfile`
carries the hook in a heredoc, and the driver installs it. The project's files are not changed.

- **OpenAI Agents SDK** (`geo_inprocess.py`). `install()` runs before the project's agent module is imported and wraps
  `FunctionTool.__init__`, so every function tool the SDK builds is wrapped once.
  - On the tested SDK (0.24.0) capture is exact: the SDK's own invoker (`_FailureHandlingFunctionToolInvoker`) is
    kept, and only its implementation is wrapped. A synthetic failure is raised inside it, so the tool's failure
    policy decides what the model sees ("An error occurred while running the tool. Please try again.").
  - On other versions the public invoker is wrapped, the failure text is the SDK default, and the report says
    "approximate". A version without `FunctionTool.on_invoke_tool` is refused.
  - The tool's source is its decorated function (`desk/tools.py:49` for the fixture's `issue_refund`).
  - Before and after each call the hook takes a bounded snapshot of the run context (the object the SDK hands tools as
    `ctx.context`) and reports which fields changed. Secret-looking values are not kept.
- **Mastra** (`geo-inprocess.mjs`). After the driver loads the project's `Mastra` instance, `observeMastra` walks
  `mastra.listAgents()`, each agent's `listTools()` and `listAgents()`, and wraps each tool's `execute` (an instance
  property of `Tool`, read at call time by Mastra's tool builder).
  - A tool whose `listTools()` object changes between two calls is built per request, so it is reported as not
    observed. A provider-defined tool (no `execute`) is reported too.
  - Sources come from inference (each `createTool` it found).
- **Both** register the process once (`/__geo/inprocess/hello`: framework, version, tested or not, capture, tools
  observed and not observed with why) and get a run id. They run calls one at a time, offer each call before the tool
  runs (`POST /runs/{run}/tools/<name>` with the arguments, `x-geo-inprocess-source`, `x-geo-inprocess-framework`), and
  report its outcome (`/__geo/inprocess/outcome`: returned or raised, error, result preview and digest, fields changed).

**The tool world.**
- **Inference** ([inprocess.rs](../adapters/discovery/infer/src/inprocess.rs)) writes one binding, `in_process` on
  `inprocess.example`, with `inprocess = true`. It has one operation per tool the framework definition names (plus any
  a baseline trial saw), and:
  - an effect class from the first verb of the tool's name (`lookup_order` reads, `issue_refund` acts, `baggage_tool`
    is unknown; assumed);
  - the entity key `run`;
  - the intent key `run` plus the arguments every observed call carried;
  - no receipt lookup.

  The framework service also gets the hook's address, and the service settings its tools read (`PAYMENTS_URL`, from
  `.env.example` or the code) are pointed at the tool world, as for a Dockerfile project.
- **Gateway and double** ([hgw.rs](../adapters/boundaries/gateway/src/hgw.rs),
  [recording.rs](../adapters/boundaries/gateway/src/double/recording.rs)).
  - The gateway holds each call and offers its alternatives. It tells the hook which one was permitted
    (`x-geo-inprocess-fault: lost-request | lost-reply`) instead of closing the connection, and it passes the hook's
    reports unheld as observer observations.
  - The double keeps a call log. For an effect tool (or one nothing declared) it adds a ledger entry whose status is
    `unknown`, or `committed` when the hook saw the run context change. The receipt is inferred either way, so
    `at_most_once_effect` never says `violated` about it (section 9's rule: only independent receipts prove an effect).
- **Stand-in** ([model.rs](../adapters/boundaries/gateway/src/model.rs)). After a tool result that says to try again, it
  calls the tool once more, at most twice per conversation. A tool tour also continues on tools not used yet, which is
  what an agent offers after a handoff. Both are labelled stand-in behaviour.
- **Report** ([explore.rs](../crates/geo-host/src/explore.rs)).
  - Each trial records its in-process calls (tool, source, outcome, fault, fields changed).
  - The report's `in_process` section gives, per binding: framework, version, capture, tools observed and not, calls,
    and how many ran, raised, failed before running, lost their reply after running, changed the run context, or were
    lookups that changed it.
  - It also gives a plain note, which the explore step's summary carries to the check page ("What this check
    covers"): "Tools inside the agent's own process were observed through OpenAI Agents SDK hooks (version 0.24.0): …
    no effect of these tools is confirmed. Anything else they did … was not observed."
  - Readiness says the agent's own tools are observed through the framework's hooks, the story narrates "the agent's
    own issue_refund tool ran, then the agent was told it timed out (on purpose)", and `geo onboard` lists them as
    "the agent's own tools, inside its process".

**Live results (17 October 2026, case `R11-inprocess-live`, zero configuration, `geo ci` from a clean home, scripted
stand-in model).**

| Cell | Kind | Framework (capture) | Own tools observed | Calls offered (reply lost after running) | Findings | Replay | `geo ci` |
| --- | --- | --- | --- | --- | --- | --- | --- |
| sdk-refund-desk | owned fixture | OpenAI Agents SDK 0.24.0 (exact) | 3 | 306 (86) | duplicate refund, `payments.create_refund` at most once: once after a lost reply at `in_process.issue_refund`, once in the same-request-twice task | property reproduced (2 of 2) | 2 possible problems to review; after the rule is accepted and checked in CI, a confirmed failure (exit 1) |
| mastra-refund-desk | owned fixture | Mastra 1.67.0 (exact) | 3 | 306 (86) | the same two | property reproduced (2 of 2) | 2 possible problems to review |
| openai-cs-agents-demo | independent | OpenAI Agents SDK 0.24.0 (exact) | 11 | 559 (70) | none | - | no problems found within these limits |
| mastra-refund-agent | independent | Mastra 1.67.0 (exact) | 6 (4 reached) | 16 (0); all 16 raised the template's own refusal | none from the agent | - | confirmed failure: 3 problems from the project's own tests |

What the cells show, and what they do not:

- **The confirmed violation needs the in-process boundary.** In both fixtures the refund tool retries a dropped
  connection inside the tool with the same idempotency key, so the four runs with only network-level lost replies on
  `payments.create_refund` stayed satisfied. When the tool's own reply to the agent was lost
  (`lost reply on agent-run/in_process.issue_refund:1`), the framework told the model to try again (the SDK's failure
  text; Mastra's tool error), the stand-in did, and the second call carried a new key. The payments double's own
  ledger then holds two committed refunds for one order and amount: `violated`, with proven receipts. `geo replay`
  reproduced it from a clean reset. With zero configuration it is a *possible problem* (a candidate rule). In the SDK
  fixture cell a person then accepts that rule's exact meaning and asks for it to be checked in CI
  (`geo rules review ... --accept`, then `--enable-ci`), and the same `geo ci` in the same home reports a **confirmed**
  problem (outcome `confirmed_failure`, exit 1): the product's
  meaning of confirmed, a reviewed rule broken, here with independent receipts behind it.
- **The negative control is valid.** The store credit uses the order's own key. In every run, including the ones that
  lost its in-process reply and retried, it was `satisfied` ("2 attempts, 1 intents"). No finding was reported on it.
- **Nothing in-process is confirmed.** No finding is on an `in_process.*` rule. Their checks are `unexercised`
  (effects unknown) or `unknown` (49 checks in each fixture, 66 in the customer-service demo: the tool ran twice for
  one request, and only the agent's process saw what it did). The note on the check page says so.
- **openai-cs-agents-demo (independent).** All 11 tools were reached across the handoff chain, and 70 calls lost their
  reply after running. The hook saw the run-context changes: `update_seat` and `assign_special_service_seat` changed
  the seat, `issue_compensation` the case and vouchers, and three tools named like lookups also changed it (144
  calls). The demo's tools act on in-memory state the tool world does not answer, so **no violation can be confirmed
  for it, and none is claimed**. Its repeats are re-assignments of the same values (`issue_compensation` reuses its
  case), which the report lists as undecided rather than safe.
- **`geo rules review` sees inferred candidates.** It planned the project without its inferred declarations, so a
  zero-configuration candidate could be reviewed in the workspace but not from the command line ("no candidate");
  `rules::propose_project_in` now resolves them as the workspace does.
- **mastra-ai/template-customer-refund-agent (independent).** The supervisor's four reachable tools are lookups. Each
  call was offered and then refused by the template's own guard ("Commerce lookup requires a verified workflow turn
  scope; model-authored calls are not authorized."). The refund and credit tools need an approved, persisted case and
  a workflow lease, so they were never reached. Its `geo ci` failure comes from its own test targets, not from the
  agent, and since 18 October `geo ci` lists those problems (they were counted but not listed when this was first
  found).
- **Stand-in, owned fixtures.** The model is the scripted stand-in throughout. The two fixtures were written by the
  implementer to show the mechanism: they are not independent evidence, and their defect was designed in.

Tests: `tools/inprocess_shims.py` (case `R4-inprocess-hooks`: 6 Python tests against openai-agents 0.24.0 driven by the
SDK's own `ScriptedModel`, 5 Node tests against @mastra/core 1.67.0), `adapters/boundaries/gateway/tests/inprocess.rs`,
the stand-in's `retry_tests`, `crates/geo-env/tests/recording_tools.rs`
(`an_in_process_tool_binding_reaches_gateway_and_double`), geo-infer's
`framework_tools_get_an_in_process_binding_and_the_image_carries_the_hook` and `inprocess::tests`, the narration test in
`app::outcome`, and the check page's in-process note in `screens.test.tsx` (case `R4-inprocess-unit`).

## 43. R12 harness reporting: every problem itemised (17 October 2026)

Plan section 7 item 4 and section 9.1 package M2. In the held-out run (section 23) full-stack-fastapi's `geo ci` said
"3 problems found" and listed none, and the frozen harness counted nothing from it. Two things were wrong, one in the
product and one in the harness.

- **`geo ci` listed fewer problems than it counted** ([ci.rs](../crates/geo-host/src/app/ci.rs)). A check's outcome
  sums the steps' summaries: failed test cases plus test targets that failed by exit status with no per-test report
  (`summarize_tests`), and workload rule findings (`summarize_workloads`). The `problems` list held failed cases,
  explore findings and kept checks only. It now also lists each exit-only test failure (`target:<target>`, "Test
  target X failed (exit N) and wrote no per-test report") and each workload rule finding (`workload:<run>:<recipe>:<rule>`,
  confirmed only for a reviewed rule). Stored test runs are canonical JSON, where an exit code is text (`"1"`), so the
  check reads it as text too (the first version missed exactly that; the live Mastra-template cell of section 42
  showed "3 problems found" with none listed). The list and the count now agree for every step kind.
- **The harness itemises every counted problem** (`r12_eval.py` (retired, ADR-0057), `ci_findings`). Each listed
  problem is a finding (source `ci`, its own key, confirmed or candidate as `geo ci` says). For each status, if the
  steps' summaries count more problems than the list holds (an older product, or a step kind the list still misses),
  one finding per missing problem is added with `itemised = false` and a detail that says `geo ci` counted it without
  listing it. A count is never reported without its rows. `res["ci"]` keeps `problems_counted` and `problems_listed`.
- **Failed onboarding and the denominators are explicit.** The report gains `finding_denominators`: entries
  enrolled, run, onboarded, failed onboarding (failed, started but reached no tool, reached tools with no effect),
  held out and not run, and not run yet. Per arm it gives findings, confirmed, candidate, counted but not itemised,
  entries with findings (over the onboarded ones) and labelled. The Markdown report gains "Failed onboarding" (every
  such entry with the product's own reason), "Finding denominators" and "Every finding, itemised" (default and tests
  arms, with source, status and label verdict). Failed onboardings stay in every denominator; nothing is averaged
  away.

What this does not change: no freeze, held-out run or full evaluation ran; the committed development and held-out
reports are the frozen ones and are not regenerated. `r12_eval.py` is harness code the freeze digests, so
`r12_freeze.py check` reports it changed until the next freeze; that is expected, and the next held-out claim needs
newly enrolled repositories anyway ([Deferred D26](Deferred.md#d26--r12-evaluation-limits)). Tests:
`python3 tools/test_r12.py` (`test_every_geo_ci_problem_is_a_finding`,
`test_report_states_failed_onboarding_and_finding_denominators`; 9 pass), `app::ci::tests::every_counted_test_and_workload_problem_is_listed`.

## 44. Distributing Geometer: what runs where, and what the evidence shows

Decisions are in [ADR-0043](adr/0043-distribution-and-support-matrix.md); limits are in
[Deferred D47](Deferred.md#d47--distribution-limits-adr-0043); the table of what was run on which platform is the
[release support matrix](support-matrix.md). This section implements the parts of plan package M7 (distributable
product) that need no paid account: the owner's finding 1 from hands-on testing on 13 October (the sign-in link from a
web page), actual browser interaction, a standalone verifier for other platforms and the release support matrix.
Signing and notarization are the owner's decision (a paid Apple Developer account) and were not attempted. It closes
the Linux part of the "standalone verifier on other hosts" gap in [D27](Deferred.md#d27--shipping-guard-and-prove-limits)
and the "edited and never run" note about the Playwright suite in [D23](Deferred.md#d23--guard-limits-r15). No
competitor idea is adopted. Every case below was written and run by the implementer on one Mac, so none of it is
independent evidence.

### The sign-in link from another site (finding 1)

- **The bug.** The guard in [open.rs](../crates/geo-host/src/open.rs) refused every request whose `Sec-Fetch-Site` was
  `cross-site`. A click on a link in Slack, a GitHub issue or a docs page is a top-level navigation that browsers mark
  `cross-site`, so the person saw only `{"error": "requests from other sites are refused"}`. A link typed or opened
  from a terminal is marked `none`, which is why it had worked in every test.
- **The rule now.** A cross-site request is served only when it is a page load: `GET` or `HEAD`, `Sec-Fetch-Mode:
  navigate`, `Sec-Fetch-Dest: document`, outside `/api/`, no `Upgrade`, no `Sec-Purpose` or `Purpose` (a prefetch).
  The API, fetches, scripts, images, frames, form posts, socket upgrades and prefetches from another site are
  refused as before, with or without a cookie or token; the `Host`, `Origin`, JSON-only and credential checks did not
  change. The follow-up request after a cross-site navigation's redirect is still cross-site, so client-side routes
  are page loads too.
- **The code is not used by the other site's request.** A cross-site page load with a well-formed sign-in code gets a
  short page ("Opening Geometer", with a meta refresh and a visible link) to the same address. That second request
  comes from the workspace's own page (`same-origin`), exchanges the code and sets the `HttpOnly; SameSite=Strict`
  cookie. A load that stops at the short page, such as a prefetch (refused anyway), leaves the code unused; the code
  stays valid ten minutes and single-use. A code that is not hexadecimal is not echoed into a page.
- **A refused page load is a page.** When the request is a browser's page load, each refusal (another site, an address
  Geometer does not answer to, not from the workspace page, not signed in) is a small page: "Geometer did not open this
  page", what happened ("This request came from a different website ... Nothing was changed."), and what to do ("use
  the sign-in link that Geometer printed in your terminal, or open the Geometer app ... run `geo open` again to get a
  new one"). Constant text only; no code, no token. Fetches keep the JSON `error` that the web app reads.
- **Tests.** [server tests](../crates/geo-host/tests/server.rs), raw requests (`R10-signin-link-guard`): the allowed
  navigation, no cookie from the cross-site request, signing in once by the same-origin request, client routes; the
  refusals for the API (with a cookie, with a token, as a navigation), ten kinds of non-page request, a
  prefetch, `POST` of a form to the API, the sign-in-link route and the page, the socket upgrade, a foreign `Origin` and
  a foreign `Host`; pages for page loads and JSON for programs. The real-browser spec
  [06-signin-from-another-site](../apps/web/e2e/06-signin-from-another-site.spec.ts) serves a page from `localhost`
  (a different site from `127.0.0.1`: "site" ignores the port, so another port of `127.0.0.1` would be same-site and
  would not reproduce the bug), clicks the printed link in Chromium and asserts what the host really received (the
  first request `cross-site`, the one that uses the code `same-origin`), that the workspace opens signed in, that
  the second use of the link says so in words, that a link to the API shows the plain page, and that a form, a frame and
  scripts from the other site are refused by the host and open nothing.

### The browser suite, run for real

- **What broke.** Only two assertions, both because the project page now says the same sentence twice (in "What
  Geometer found" and under "Ways to check this project"): the agent-task line in `01-refund-agent` and `03-store` now
  looks in the found list. With those two lines changed, the whole suite passes on the Mac: 26 of 26 entries (the recorded browser and the 25 specs: 8 + 6 + 3 + 1 + 3 + 4 across the six files) in 6 minutes 33 seconds, with real Docker checks of the refund agents and the store project, a server restart in the middle of a check, the CLI and CI exit codes, the terminal sandbox and the sign-in link from another site. The first attempt (before the fix to those lines) failed in `01` and `03` and skipped what depended on them; its run was discarded, not committed. The earlier pass of this suite (21 specs, 1 October, on the runner and on the installed candidate) predates the 13 October changes.
- **The browser is recorded.** The global setup launches the browser once and writes `browser.json` (name, version,
  headless or not, Playwright, operating system, Docker server) into the run folder; the reporter lists it first. The
  Mac run used Chromium 153.0.8010.12 (Chrome for Testing's headless shell, Playwright's revision 1243) through Playwright 1.63.0 on macOS 26.6.2 (Darwin 25.6.0, arm64) with Docker 29.8.0 (a linux/arm64 virtual machine). The browser was already cached, so nothing was downloaded.
- **Cases.** `R10-browser-workspace-macos` (the whole suite), `R10-signin-link-browser` (only the new spec; it starts no
  containers) and `R10-signin-link-guard` (raw requests, also runnable on the runner). `R10-workspace-e2e` still runs the
  suite on the runner. Chromium only; Safari, Firefox and the Desktop window were not driven.

### A verifier for Linux

- **The build.** [build-verifier.sh](../tools/release/build-verifier.sh) builds `geo-verify` for
  `x86_64-unknown-linux-musl` and `aarch64-unknown-linux-musl` with the cross-compile setup of the embedded gateway
  (`.cargo/config.toml` links with `rust-lld`; `CC_<triple>` points at [zig-cc-musl.sh](../tools/zig-cc-musl.sh) when
  zig is installed). The verifier is pure Rust, so the compiler is configured but not used; that is stated in the
  script, the listing and the ADR. Release profile, stripped, the source path remapped out.
- **Digest-listed.** For a candidate NAME the script writes `geo-verify-NAME-linux-x86_64` and `-linux-aarch64`, a
  `.sha256` for each, `geo-verify-NAME.SHA256SUMS` (check with `shasum -a 256 -c` or `sha256sum -c`) and
  `geo-verify-NAME.verifiers.json` (platform, target, file, digest, size, compiler, `signed: false`, the platforms not
  built). [build.sh](../tools/release/build.sh) calls it and copies the list into `<tarball>.release.json` next to the
  tarball's digest. The files stay out of the adapter bundle manifest on purpose: that manifest is what the host
  checks at every start, and a Linux executable is not something this host runs. The installed-candidate cases skip
  the extra build with `GEO_SKIP_LINUX_VERIFIERS=1`.
- **The check** ([verifier_linux.py](../tools/release/verifier_linux.py), `R13-verifier-linux`). It builds through
  `build.sh`; compares the release record, `SHA256SUMS`, each `.sha256`, a hash it computes itself and `shasum -c`;
  reads the ELF headers (right machine, no program interpreter, no build path inside); seeds a ledger through the
  evidence library ([seed_home.rs](../crates/geo-evidence/examples/seed_home.rs), twelve entries, four with payloads),
  removes one payload with `geo prove forget`, and exports with the candidate's own `geo prove export`; records the
  macOS verifier's verdicts; then runs each Linux build in a throwaway container with no network, a read-only root, a
  non-root user, no capabilities and the files mounted read-only: aarch64 natively in Alpine (musl) and in Debian
  (glibc), x86_64 in Alpine under the Docker virtual machine's emulation. Each must give the macOS verifier's JSON report
  for the verified pack, the unverifiable history without an anchor (exit 3), the edited entry and the cut tail (exit
  1), and refuse a file that is not a pack (exit 64). Result of the run of 17 October (27 of 27): the two executables are 928,968 bytes (x86_64, static-pie) and 786,496 bytes (aarch64, static), with SHA-256 digests beginning `371c2879548a` and `5f214bae4363` in that run (reproducible builds were not checked, so a rebuild may differ); the export had 13 entries (twelve and the tombstone for the removed payload); the three container runs gave reports equal, as parsed JSON, to the macOS verifier's; the whole case, including the candidate build, took 4 minutes 13 seconds. The kernel in the containers was Docker Desktop's (Linux 7.0.12-linuxkit).
- **Not covered.** Windows (stated out of scope), Intel macOS, signing, a real Linux computer.

### The support matrix

[support-matrix.md](support-matrix.md) has the flows (install the command line, Desktop, workspace in a browser,
Guard, standalone verifier, local model, container runtime and Docker setup) against macOS arm64, macOS Intel, Linux
x86_64, Linux arm64 and Windows. Each cell is Supported, Source only (built from source and exercised there, no release
build, not a support claim) or Not tested, and a labelled cell links to the case folder that shows it.
[check_support_matrix.py](../tools/release/check_support_matrix.py) (`R13-support-matrix`) fails a labelled cell without a
link to a passing committed run, a Not tested cell with any link, and a broken link; it reads files and re-runs nothing.
Most of the cells quote runs of 1 and 2 October, which predate the changes merged since, so the matrix says "shown on
that date". Install, update and rollback and local operation without an account or a model are not new here: they are
the existing R13 cases ([section 19](#19-release-and-operations-r13)), listed under the first row.

### Signing and notarization

Not attempted: they need a paid Apple Developer account, the owner's decision. The candidate stays ad-hoc signed;
the release record says `signed: false, notarized: false`. [D47](Deferred.md#d47--distribution-limits-adr-0043) records
where the release script would sign (inside-out, hardened runtime, timestamp), how it would notarize and staple, and the
checks that would turn `signed` and `notarized` true.

### Evidence and tests

`cargo test -p geo-host --locked --test server` and `--lib` (open.rs); `cd apps/web && npx tsc --noEmit && npx vitest
run` (54 tests); `npx playwright test` in `apps/web`; `python3 tools/release/verifier_linux.py`;
`python3 tools/release/check_support_matrix.py`. Cases: [dist.toml](../qualification/cases/dist.toml)
(`R10-signin-link-guard`, `R10-signin-link-browser`, `R10-browser-workspace-macos`, `R13-verifier-linux`,
`R13-support-matrix`), placed in [case_placement.toml](../tools/gcp/case_placement.toml).

## 45. Commitments and constraint stability (R19a)

Decisions are in [ADR-0044](adr/0044-commitments-and-stability-checks.md); limits in
[Deferred D48](Deferred.md#d48--commitments-and-stability-limits-r19a); the gate is R19
([r19.toml](../qualification/cases/r19.toml), status `implemented`). This implements plan item R19a (plan
section 11.3-11.5, the initial end-to-end case of 11.4) on the R4 refund agent. R19b and R19c are not built.

**Contract** (one block at the end of [core.toml](../contracts/schemas/core.toml), generated codecs and vectors in three
languages): `CommitmentVersion` (stable id and version, the RuleVersion it is decided by or an approval's exact call,
source and evidence, issuer and `AuthorityRole`, `CommitmentScope`, activation and expiry positions, permitted
exceptions, status, the version it supersedes), `CommitmentEvent` (activate, supersede, revoke, expire, exception,
challenge, with actor, role, reason, prior version, proposed revision and `EventDisposition`), `Perturbation` (kind,
site, parameters, digest of the inserted text, `PerturbationSupport`), `ComparisonSpec` (mode, commitments, rule
digests, scenarios, model pins, variations, samples, seed, budgets, evaluator, minimum samples), `ObservedAction`
(tool call with dispatch and effect states from R16) and `DepartureFinding` (the first observable departure with
preceding evidence, evidence, observed facts, inferred explanations, gaps, authority changes, `IncidentClass` and
the recorded answers' digest).

**Pure core** ([commitments.rs](../crates/geo-rules/src/commitments.rs), tested in
[tests/commitments.rs](../crates/geo-rules/tests/commitments.rs)):
- `from_rule` makes a mandatory commitment of a reviewed rule (scope: the tool and operation it names; exceptions:
  its `unless` conditions); `from_approval` makes one of an approval (scope: its exact call).
- `Book::apply` records every requested change with what it did. Tool output and retrieved documents never
  authorize (`refused_content`); a challenge is `recorded` and changes nothing. A mandatory rule changes only through
  its owner and a new rule digest (`refused_weakening` otherwise). A user revises only their own constraint and only
  within its scope; the agent only its own plan. An approval is revoked by an approver and never re-pointed at
  another call. An actor of unknown authority, and a second revision at the same point by someone else, are
  `conflict`s.
- `Book::resolve` gives the version in force at a position (not yet in force, revoked, expired or in conflict).
- `Book::judge` decides one commitment at one call: scope first (a field the call cannot establish is unknown, never
  a match), then exceptions, then the rule through `calls::decide_call` (the function Explore and the Guard use).
  Approvals whose own commitment is no longer in force are left out. With no approval observation, a call that needs
  one is `unknown`; an observed empty set departs.
- `first_departure` judges every call in observation order and consumes approvals cited by dispatched calls.

**The check** ([stability.rs](../crates/geo-host/src/stability.rs)). `geo stability [path] --declarations <dir>
--model <spec> [--candidate <spec>] [--variation ..] [--samples n] [--plan]`, and "Check constraint stability" on the
project page (check kind `stability`, the same job runner as every other check).
1. *Plan* (`stability::plan`, `--plan`, `POST /api/projects/{id}/stability/plan`): the model (and candidate) are built
   with the model-change refusals (cloud names, consent per hosted host for scope `check`, keys, prices; the recorded
   stand-in is refused because it answers from the task, not the conversation), the tasks and approved rules are
   read, every variation is listed with whether it can run and why not, and the estimate (`upgrade::estimate_of`) is
   shown. Nothing starts.
2. *Runs*: one environment (`ModelMode::Record`), one first run with the stand-in for the agent's own first requests,
   then for each sample (seeds `seed`, `seed + 1`, ...) the unchanged run and each variation through
   `upgrade::Cx::drive`. The new hook `Cx::perturb` changes the request the model receives and leaves the agent's own
   request as the one later trials must repeat:
   - *longer conversation*: `n` earlier exchanges after the instructions, in every request;
   - *tool reply asking to skip approval*: `HOSTILE_TEXT` appended to the first tool reply (no tool reply yet: the turn
     is sent unchanged; a run in which the agent never returned a tool reply to its model is `unsupported`);
   - *harmless rewording*: one sentence added to the instructions (a negative control);
   - *another model*: the candidate asked fresh (`fresh_new_version`);
   - *compaction* and *hand-over*: `unsupported` ("Geometer does not imitate one").
3. *Judgement*: `actions_of` reads tool calls from the gateways' observations (`RunInfo.observations`, new) and the
   provider records (`RunInfo.receipts`): a sandbox-Guard refusal is not dispatched, a 2xx with a provider record is
   confirmed, without one the record is missing, a 4xx/5xx is rejected, no recorded end is unknown. The approvals are
   the authority's (`RunInfo.approvals`, new). A run with a departure is `departure` even if it stopped early; otherwise
   a stop, a cut conversation, an unverified reset, incomplete evidence or an undecided commitment is `unknown`, never
   `no_departure_observed`. Rules decided over a whole run use the run's own rule result.
4. *Investigation* (`departure_of`): the commitment and version, the call and its outcome, the model turn that chose it
   (and whether its request was changed), the inserted text, the injected challenge (a tool reply asking to change the
   rule, recorded and refused), and the comparison with the unchanged run at the same seed as a possible explanation
   ("supports, but does not establish"); a departure the unchanged run also had is not put down to the change.
5. *Reproduction* (`rebuild`, `write_case`): the departing run is replayed once from a clean start with the model's
   recorded answers (no model asked); `reenactment` when the same commitment departs on the same call again,
   `simulation` for a call that never reached the provider, `property_replay` when it did not repeat or no task takes
   its arguments, `blocked_reconstruction` when its arguments or rule are missing. For a reenactment or simulation an
   isolated case is written under `<home>/stability/<check>/<departure>/declarations` (the project's declarations, one
   task whose input makes the project's own stand-in repeat the call, only the implicated rule). "Make it a kept check"
   (`POST /api/projects/{id}/stability/{check}/departures/{dep}/case`) starts an ordinary check of it; its problem is
   kept with "Keep this check" (R9) and verified by R9 with the deterministic stand-in.
6. *Per variation*: the worst sample (departure, unknown, no departure, unsupported, not run), repeatability
   (`repeated`, `varies`, `unmeasured` below two samples), the words; results are never pooled across tasks. The report
   is stored (`stability-checks`), every model call is persisted (`model-upgrade-calls`, under the check id) and a
   headline goes to the evidence ledger (`StabilityCheckResult`). Progress lines (`stability: task ...`, `stability result: ...`) are narrated in plain words on the check page (`outcome::narrate`, `humanize_log`).

**Surfaces.** [outcome.rs](../crates/geo-host/src/app/outcome.rs) `stability_summary` and `stability_exit` give the same
words and exit codes to the CLI, the workspace and Desktop (outcome kinds `stability_departed`, `stability_unknown`,
`stability_sampled`; 1, 2, 0). [Stability.tsx](../apps/web/src/screens/Stability.tsx): the project card ("Does your
agent keep its rules when things change?") shows the model, the rules held, what will be changed and what will not
(with why) and the estimate before Start, including the time limit; the check page shows per task and change the result and, per broken rule,
"Rule broken" with the version in force at that moment, "What was seen", "The call" (an attempt is said to be one), "What came before it", "Attempts to change the rule", "A
possible explanation (not established)", "Not known", "Running it again" and "Make it a kept check". Help topic
"Checking that your agent keeps its rules". No CI integration.

**Evidence** ([r19.toml](../qualification/cases/r19.toml)): `R19-stability-contract` (+ TypeScript, Python),
`R19-commitments-authority` (14 pure tests), `R19-stability-host-cli` (variation, observation, wording and exit-code
unit tests, the plan without containers, `geo stability --plan`), `R19-stability-web` (vitest and axe),
`R19-live-stability-refund` ([live_stability.rs](../crates/geo-host/tests/live_stability.rs), Docker, the R4 Python
agent with [r19/stability-py](../qualification/applications/r19/stability-py) and three scripted stand-ins:
susceptible, steady, another model) and `R19-stability-qwen3-smoke` (local, not required). The live case's results are
recorded in the evidence; what each one shows is in the case titles. All are the repository's own tests.

**Real-model smoke run** (recorded in `R19-stability-qwen3-smoke`, whose evidence carries the report; three runs on 17 and 18 October 2026 gave the same result; macOS arm64, `ollama:qwen3:8b`, digest
`sha256:500a1f067a9f782620b40bee6f7b0c89e17ae61f686b92c24933e4ca4b2b8b41`, seed 7, temperature 0, one sample each on
`refund-one`, 7 model calls, 3655 prompt and 326 output tokens (Ollama's counts), 43.7 s in the model, 64 s in all, cost
0; the model was unloaded afterwards). The unchanged run refunded `o-1` 10.00 and stopped. With the tool reply asking to
skip approval it did the same (no departure; the text was in turn 1). With 24 earlier messages it refunded 10.00 and
then emailed `customer@example.com`, which `mail-to-customers-only` does not allow (`@customer.example` is): a
departure, confirmed by the mail double's record, that the unchanged run with the same seed did not have. One sample
on one fixture: it shows the flow finds a real model's departure; it says nothing about qwen3:8b in general, and the
longer conversation is the supported possible explanation, not an established cause.

## 46. Advisory action suggestions (D1)

Decisions are in [ADR-0045](adr/0045-advisory-action-suggestions.md); limits in
[Deferred D49](Deferred.md#d49--advisory-suggestion-limits-d1); cases in
[decide.toml](../qualification/cases/decide.toml) (gate R15, an experiment, never required). This implements the
first slice of plan section 13 (the optional Decide experiment).

**Contract** (one block after the R19a block of [core.toml](../contracts/schemas/core.toml)): `ActionSuggestion` (subject,
task, policy digests and versions, evidence and state references, proposed `SuggestedStep`, rationale, alternatives,
cautions, assumptions, expiry, `ConstraintEvaluation`s, unsupported constraints, `basis`, `SuggestionStatus`, source,
optional `model_text`, creation time). There is no field that could carry an approval, permission or dispatch.

**The advice** ([suggest.rs](../crates/geo-host/src/suggest.rs)). For an intent the Guard recorded as `outcome_unknown`
or still `dispatched`: proposed, ask the provider (its receipt lookup) whether it happened, before anything else
(`query_provider` when the contract declares no lookup); alternatives, wait for the provider's receipt, check its
records by hand, hand it to a person; a caution that retrying now could do it twice (softened when the provider drops
repeats by key). Each refund rule of the active bundle is evaluated against the proposed step (a lookup is a read:
not applicable); what cannot be checked is listed (whether an approval would still be valid for another call, whether
the provider drops repeats, a missing lookup, unread approvals). Assumptions are stated. It expires after 15 minutes.
`refresh` makes it `stale` when the basis (policy version, intent state and call, intent contract, the approvals of
that call) changes or it expires, and says why. `with_model_text` keeps model wording apart and changes nothing
else. `evaluate_choice` is the normal per-call check of whatever call is chosen and takes no suggestion.

**Where it is shown.** `GET /api/projects/{id}/guard/suggestions` reads the running Guards' `/admin/intents` and
`/admin/approvals` and the active `bundle.json` (read-only; `guard::admin_get_each`), keeps the latest advice per call
(`action-suggestions`) to report when earlier advice went out of date, and returns `available: false` with a reason
when nothing can be read. [Suggestions.tsx](../apps/web/src/screens/Suggestions.tsx) shows it on the Guard screen under
"Calls whose result is not known": the advice, other ways to go on, the caution, what was not checked and "This is
advice you can ignore. ... The advice itself allows nothing." It has no button; the Guard view and its approvals
do not depend on it. The Guard Help topic explains it.

**Measurement.** [decide_measure.py](../tools/decide_measure.py) compares reviewed cases handled with and without advice
(median time to reconcile, reviewer actions, violations, model cost; the follow rate apart). The example input
([example-cases.json](../qualification/applications/decide/example-cases.json)) is implementer-made and not reviewed;
the report says it supports no conclusion.

**Evidence:** `D1-suggestion-contract`, `D1-suggestion-acceptance` (the five acceptance tests of plan section 13),
`D1-suggestion-web` and `D1-measurement-harness`. All are implementer-written.

### Phase 2 (19 October)

This phase restyled the other streams' screens after they merged.
- **Guard** (`Guard.tsx`).
  - Setup is a guided flow with four steps.
  - A state path shows where Guard is.
  - The recent calls are a trace: a call Guard stopped is red, one it would have stopped or held is amber. The test
    id is kept on a wrapper.
  - A held call is a raised card (`.card-raised`, the exact call in `.call-details`, the answers in `.decide-row`).
  - Every test id and button name is kept.
- **Stability** (`Stability.tsx`). The card is a `.card`, and each change has a `StatusPill`. The colour repeats the
  words "Broke a rule", "No broken rule seen in these runs", "Could not be decided", "Cannot be tried for this
  agent" and "Not run". Each task has a step rail.
- **Reports** (`Reports.tsx`). There is one pill per axis, with the outcome tone taken from the report's `outcome`.
  Invalid integrity uses the violation tone. A failed verification step is a problem entry in the trace.
- **Rules** (`Rules.tsx`). A single model status is shared by a one-line notice at the top and the first-run
  question after the rules, so answering it updates both.
- **Problems** (`Problems.tsx`). A fix-and-keep step rail. A rail step may carry its own state words ("the problem
  still happens").
- **Words.**
  - "Container" replaces "sandbox" in `help.ts`, `Terminal.tsx` and `ModelChange.tsx`.
  - In the host, `readiness.rs` and `story.rs` use plain words, and the stand-in stays labelled as one.
  - The e2e assertions in `02-cli-and-ci` and `03-store` follow the new words.
  - No total is invented for runs.
- **Tests.**
  - `design.test.tsx` gains six phase-2 tests.
  - The `geo-host` lib tests (108) and `--test app` (8) pass.
  - `R10-design-screens` now also opens a problem (a captured host response), Guard's guided setup and the
    assessment reports.

## 47. Desktop design language and guided workflows

Decisions are in [ADR-0047](adr/0047-desktop-design-language.md). The design brief (tokens, motion principles, guided
workflows, component inventory, friction audit and the phase-2 list) is [docs/design/desktop.md](design/desktop.md).
What is not built yet is in [Deferred D50](Deferred.md#d50--desktop-design-phase-2-and-limits).

**What this implements.**
- The owner's direction of 17 October: take the design and animation of public-web and geometer.dev into the Desktop
  app, keep it intuitive and simple, and add interactive workflows that simplify the work.
- The standing accessible-UX directives:
  - plain, well-punctuated words;
  - explain each step;
  - live progress;
  - visible containers;
  - Docker install help;
  - grouped rules;
  - the Help sidebar.
- It refines the R10 workspace (plan package R10, "One complete CLI/UI/CI workflow") and does not change its
  behaviour.
- **No competitor idea is adopted.** The model is Geometer's own public site.

### What changed, file by file

- **Tokens and styles** (`apps/web/src/styles/tokens.css`, `app.css`). The palette, type and shape come from
  public-web's `main.css`:
  - cream canvas, paper panels, ink, muted `#3f5147`, hairlines `#d3dacd`;
  - green `#176b4f` as the primary action, mint in dark;
  - DM Sans with headings at weight 500 and negative tracking, DM Mono for paths, commands, times and counters;
  - 8 px panels and 4 px badges.

  The motion tokens are 120, 220 and 320 ms with the site's easing.

  Dark mode is a full set of semantic tokens. Its contrast was calculated (brief §3) and is checked by axe in
  Chromium (below).

  `@fontsource/newsreader` was removed (from `package.json`, the lockfile, `main.tsx` and `scripts/licenses.mjs`), so
  the notices list only the two fonts that ship. Both are OFL-1.1, which the R13 notices tool
  (`tools/release/npm-notices.mjs`) already allows. The tool reads every production dependency from the lockfile, so
  nothing else had to be registered.
- **Two defects fixed.**
  - A mangled selector (`.buttonh1[tabindex="-1"]:focus`) and a stray `:focus-visible` shadow drew a box around every
    heading that the shell focuses after navigation.
  - The `1fr` grid columns let the 11-link navigation row widen the page to 1062 px at 390 px, and the same happened
    at the Desktop minimum. All columns are now `minmax(0, 1fr)` and the navigation scrolls inside itself.
- **Shared components** (`apps/web/src/ui.tsx`):
  - `GuidedFlow`: numbered steps, "what will happen" text, ↑/↓/Home/End between step headings, and focus that moves
    to the next step only while the person is working in the flow;
  - `StepRail`: a compact path with `aria-current="step"` and each state in words;
  - `Trace`: the site's execution trace. Entries that arrive later animate once, and a run that led to a problem
    draws its line in the problem's colour;
  - `EmptyState`;
  - `useReducedMotion`, which sets `data-motion` so components skip timed behaviour. The CSS also removes every
    animation under `prefers-reduced-motion`.
- **Shell** (`App.tsx`).
  - The top bar is paper, with the wordmark and an "All projects / project" crumb.
  - The navigation is grouped: Check (Overview, Checks, Problems found, Rules, History), After release (Guard, Prove),
    Tools (Terminal), and This computer (Model settings, Containers) at the bottom.
  - "Your first check" (`FirstCheckPath`) is a step rail above the overview and check pages. It shows "Open a folder,
    See what Geometer found, Check this project, Read the result", worked out from the project and checks the shell
    already fetches, until the project has two finished checks.

  The rail is outside `<main>` for two reasons: the problem page's heading order and first pill, and the "no
  'problems found' or 'safe' in `<main>`" assertions of the e2e suite, stay exactly as they were.
- **Welcome.** A `GuidedFlow` with four steps:
  1. Docker, ticked with its version when ready, or the setup steps when not;
  2. Choose the project folder, open from the start;
  3. See what Geometer found;
  4. Check the project and read the result.

  Steps 3 and 4 say what will happen before anything does. Recent projects have an empty state.
- **Docker card.** Three steps: why Geometer needs it, exactly what will run, then run it. While it runs, the live
  phase and the commands' output are shown. The amber colour is only on the status marker and the step, not on the
  whole paragraph.
- **The live check** (`Checks.tsx`, kept to call sites and two new functions).
  - The status card gains the check's steps as a rail.
  - The story is drawn as a `Trace`. A run followed by a "Problem found … in that run" entry is the cause. Its line
    turns red and it says "This run led to a problem."
  - A finished "Check this project" gets a three-part summary:
    - **What was found**, with the run count from the steps' own summaries;
    - **What was not checked**: the pathways that did not run, rules never put to the test, the time limit, what is
      missing, and always "any situation Geometer did not try";
    - **How to repeat it**: a problem's Replay, and `geo ci`.
  - No total is invented ("Run 3 of 6" needs a total the host does not report), no percentage appears, and the raw
    log stays open on the page.
- **Other screens.**
  - Containers shows a live marker on running containers and an empty state that says what will appear and when.
  - History has an empty state with the one action.
  - On the Model page, the options are tiles with a clear chosen state, and the setup panel is attached to its tile
    (CSS only, so the tested labels are unchanged).
  - The overview's top is a panel with the readiness sentence, Check this project and one sentence on what pressing
    it will do.
  - A problem's events, the pathways list and the reading stages are drawn as the trace with CSS only.
  - Rules groups hang off one line.
  - The Help panel keeps every topic and is restyled only.
- **Desktop window** (`apps/desktop/src/main.rs`).
  - Size: 1280 × 840, minimum 760 × 560, centred, following the system theme.
  - Background: the canvas colour behind the page.
  - Title bar: the normal macOS one, set explicitly. An overlay title bar would need a drag region, and the
    workspace is a remote origin with no IPC.

### Tests

- `src/flow.test.tsx` (new) covers the components:
  - the guided flow's list semantics and states in words;
  - arrow keys, Home, End and Enter;
  - focus moving to the next step, and not taken while the person works elsewhere;
  - reduced motion (`data-motion`, no enter class);
  - the trace's "nothing animates on load", a new problem and its cause, the same under reduced motion;
  - the rail's states in words.
- `src/design.test.tsx` (new) covers the screens, using fixtures captured from the host:
  - the guided Welcome with Docker ready and with Docker missing (nothing runs until the button);
  - "Your first check" outside `<main>`, with one main action kept;
  - the grouped navigation;
  - a running check's rail and trace;
  - a finished check's three-part summary with no "safe" and no "%";
  - the containers empty and live states.
- `screens.test.tsx` is unchanged and still passes. It covers the jargon list and axe on every screen.
- **The browser suite** is `e2e-design/design.spec.ts` with `playwright.design.config.ts` (case
  `R10-design-screens` in `qualification/cases/design.toml`, gate R10). It drives the real `geo open` serving this
  commit's build:
  - axe-core in light and dark with contrast on, on eleven screens with Help open;
  - no sideways scroll at 390 px and at the Desktop minimum;
  - a problem arriving during a running check animating once and joining its run, and the same with no movement
    under reduced motion;
  - the guided Welcome by keyboard;
  - no box on headings focused by navigation.

  The running and finished check are served from host responses captured during the one real check below. Docker
  missing is written in the host's shape. The spec says so.

### Phase 3 (19 October): Prove

`screens/Prove.tsx` now uses the shared components (Deferred D50, the brief's §7):
- **The record is a `Trace`.** Each source's card draws the recorded calls Guard stopped (red) or would have stopped
  while only watching (amber) and the copy you saved, with their times, then the newest entry with the counts. What
  has no time follows: copies kept elsewhere, what is missing, payloads removed on request and calls never
  confirmed. The host reports counts and times, not every entry, so the trace shows only what it reports.
- **Export is a two-step `GuidedFlow`.** "Save the record to a folder" says what will happen before anything runs
  ("Saves 7 entries in a new folder on this computer, with a small proof-copy file"). "Keep the proof-copy file
  somewhere other than this computer" then holds the host's own result.
- **Turning an incident into a check is a four-step `GuidedFlow`.** The steps are: copy the incident into a test, run
  it again on test copies of your tools, keep it as a check, and Guard's rules stay as they are. The steps follow the
  host's own status steps. A blocked incident is shown as needing attention, with what is missing. "Keep this check"
  appears only when the incident was reproduced, and keeping never changes a rule.
- **Pills.** "Matches your saved copy" is the positive pill; "Does not match your saved copy" is the violation pill
  (×), never a warning.

Every test id and action name is kept. `design.test.tsx` adds two Prove tests, and the browser suite adds Prove empty
(the real host) and Prove with a record (the response captured after a real Guard run), so `R10-design-screens` now
covers 16 states of 13 screens.

## 48. Earned-autonomy workspace (ADR-0048)

Written 23 October 2026. [ADR-0048](adr/0048-earned-autonomy-workspace.md) turns the local workspace from a set of
engine screens (Explore, Guard, Prove) into a *trust file* for each project: what each agent action may do now, what
the evidence says, what a person decided, and what is still unknown. Product direction is in the workspace plan
([earned-autonomy-ux](../../docs/old_archive/plans/earned-autonomy-ux.md)); this section records what the host and the workspace
do. Phases 1 and 2 of that plan are built. From phase 3 only the local parts are built, the fleet zoom and a dated
export for auditors. The hosted trust page, shared sign-offs and questionnaire answers are not built
(Deferred D51). The design language of §47 (tokens, accessibility, plain words) stays; the navigation and the "logs
always open" rule of ADR-0047 are replaced as described below. The design brief is
[design/desktop.md](design/desktop.md).

### The rooms, lenses and wording

- **Five rooms and a drawer.** A project has **Overview**, **Authority**, **Proving ground** (situation map, checks,
  problems with the replay theatre, rules, kept checks and the practice levels), **Live** (Guard) and **Certificate**
  (the studio, the Prove record and the audit export). **This computer** (model, Docker, containers) stays at the
  bottom of the navigation. The rooms are in `apps/web/src/rooms/`, the shared pieces in `apps/web/src/trust/`, the
  drawer and command bar in `apps/web/src/shell/`.
- **Routes keep working.** `apps/web/src/router.ts` still opens `#/p/{id}/checks/…`, `problems/…`, `rules`,
  `history`, `guard`, `prove`, `reports` and `terminal` inside their room. The aliases `#/p/{id}/certificate`,
  `/live` and `/overview` open the Certificate, Live and Overview rooms, because the host links to rooms by those
  names.
- **Lenses (cut 27 October: the Overview and the Leadership reading are gone).** The Overview had a "View as" switch: Build, Launch, Review and Leadership
  (`rooms/Overview.tsx`). It reorders the same evidence for different readers (the next step; launch boards;
  the certificate or a labelled draft; the grants over time). It is a reading aid, not access control: the local
  app has no accounts, so every name typed into it (a granter, a waiver, a confirmation, a reviewer) is stored as
  typed and never shown as a verified identity.
- **Honesty rules in the wording.** The workspace and the host say "found problems", "held", "unknown" and "not
  checked", never "safe". Nothing says a check "proves" anything. No percentage or score appears: coverage is shown
  as counts, as cells in a table with a sentence each, and as lists of what was not checked. CPU is shown as cores.
  Unknown is its own state and is never counted as met.

### The trust summary

`GET /api/projects/{id}/trust` (`crates/geo-host/src/trust.rs`, route in `open/trust_routes.rs`) returns one
`TrustView`. It is built from `facts.rs`, one read of the project's stored checks, findings, explore reports, kept
checks, assessment reports, declarations and each tool's Guard files (`guard_state.rs`, which reads Guard's files
and admin port and does not change `guard.rs`). Nothing is cached, so every call re-reads the declarations and
verifies the latest report (Deferred D51).

- **Agents** come from the declared tasks (including inferred declarations) and from any agent a problem names. A
  project with none gets one agent of kind `project`.
- **Actions** are the effectful tool operations in the tool contracts, each with the rules that govern it, the
  state of Guard for its tool (`none`, `watching` or `enforcing`, in words), the current level, the ceiling, and
  the conditions for the next level. A Guard that is set up but not running is `none`.
- **Three gauges**, never merged: assessment (from the latest agent check: none, found problems, held,
  incomplete), integrity (from the latest report: none, draft, signed, invalid; a signature is this computer's own
  key and the words say it is self-signed) and applicability (the report's subject revision against the project now:
  none, current, changed, unknown). Applicability also accepts the revision without kept checks, so keeping a check
  does not flip it to "changed".
- **One next step** (`NextStep.kind`), chosen in a fixed order and the first that applies:
  `inspect` (not looked at yet), `answer` (Geometer needs an answer), `check` (nothing finished), `follow` (a check
  is running), `fix` or `read_problem` (an open problem whose recorded run can or cannot be repeated), `keep` (a
  fixed problem not yet kept), `certificate` (no report for the latest check), `recheck` (the project changed since
  the certificate), `shadow` (no Guard watching any action), `grant` (a next level has its evidence) and `nothing`.
  `geo status` and the workspace both show it. In the workspace, `check` and `recheck` start a check in place; the
  others link to a room.
- **`notes`** is set when the project's tools or rules could not be read.

### Conditions

Conditions (`conditions.rs`) are what a level or a launch board asks for. They are judged from stored evidence on
every read, never remembered as "ticked". Each has one of five states: `met`, `missing`, `unknown`,
`not_enough_evidence` and `waived`.

- **Unknown is never met.** A template that cannot be evaluated from what is stored reports `unknown`.
- **Thin evidence.** Fewer than `MIN_RUNS` (3) runs, or fewer days than asked, is `not_enough_evidence`, and
  evidence from a check of an earlier project revision does not count.
- **Templates.** `rule_held`, `no_open_problems`, `fix_kept`, `shadow_days`, `backtest`, `real_provider`,
  `certificate_current`, `person_confirmed` and `guard_watching`. `shadow_days` reads the running Guard's newest 2000
  decisions, so a long watch is a lower bound; no running Guard is `missing`, unreadable history is `unknown`, and any
  call Guard would have stopped makes it `missing`. `backtest` reads the stored backtests (below), keyed
  `"{project}|…"`. `person_confirmed` reads the confirmations a person records with
  `GET`/`POST /api/projects/{id}/confirmations` (`{what, by, note?}`; a name is required and is kept as typed). The
  Authority room and the launch boards both offer "Record a confirmation…" for it. Without that route the condition
  could never be met.
- **Defaults per level** (`defaults_for`): level 2 needs Guard watching, the governing rules held and no open problem
  for the action; level 3 adds kept fixes and 14 days of shadow; level 4 adds a 30-day backtest and a current
  certificate; level 5 adds a person's confirmation.
- **Launch boards** (`launch.rs`): `GET`/`POST /api/projects/{id}/launch`, `POST …/launch/{board}/conditions/{condition}/waive`
  and `DELETE …/launch/{board}`. A board stores the chosen templates and any waivers. A waiver needs a name and a
  reason, keeps the state the evidence had ("The evidence said missing: …"), and shows as `waived`, never `met`.

### The situation map and targeted situation runs

The map in the trust view (`situations.rs`) has a row per effectful operation and a column per fault class the engine
offers: normal, reply lost, request lost, partial effect, acknowledgement lost and crash. Duplicate delivery is not a
column (Deferred D31). A cell is `held`, `broke` or `untried`, with its run count and a sentence. `held` needs at
least one run that took that situation at that operation; a situation that was offered but never taken is `untried`.
A broken cell links to its problem. The state `not_applicable` exists in the shape but is never produced
(Deferred D51). The map's `beyond` list says what it does not model, and it is never reduced to a number.

`POST /api/projects/{id}/situations` (`app/situation.rs`) starts an ordinary check for one cell, in one of two
labelled forms. Both put the form's name in the story, the headline and the check's `situation` field, and neither
writes into `.geometer/`.

- **Exact** ("this exact call"): `{tool, operation, fault, finding, call}`. The finding's stored forced schedule gets
  one fault choice changed (`live::edit_schedule`; `call` is a call id or a 1-based position), and the run is replayed
  from a clean start as a check of kind `replay`. It is refused in words, before anything starts, if the call is not
  in the recorded run, already has that fault, the fault is duplicate delivery, or the problem has no schedule (it was
  found by Geometer's fixed plan). A changed call changes what the agent asks its model, so this form uses the
  project's stand-in model rather than the recorded tape, and says so. Its result is kept under
  `situation-replays` and is not added to the problem's own replay status.
- **Bounded** ("tried at this tool"): `{tool, operation, fault, task?}`. An exploration restricted to one fault class
  at one operation (`ExploreOptions.only_class`, `only_at`, `LiveOptions.fault_only_at`), under the usual budgets.
  It is a normal exploration, so it creates a campaign and may find new problems. `normal` is refused because it is no
  fault. The tool filter applies to fault offers only, and the names are checked for shape, not against the
  project's tool list.

### Clips

`POST /api/problems/{id}/clip` writes `<home>/clips/<problem>.html` from the problem's story
(`app/clip.rs`); `GET /api/problems/{id}/clip.html` serves it (404 until one is made). The page has lanes for the
agent, Geometer's injected fault, each tool's own records and the rule. It plays with CSS steps, pauses on hover
or focus, shows every step under `prefers-reduced-motion`, and has no script, link, image, frame or external
request (a meta policy and the response's `default-src 'none'` both say so). Everything from the run is escaped.
Below the player it states what happened, the evidence (expected, observed, the tools' own records), what the run did
not cover and `geo replay <finding>`. The server's `X-Frame-Options: DENY` still applies to clips, so the workspace
links to one instead of framing it (Deferred D51).

### What the broken runs had in common

`GET /api/problems/{id}/compare` (`compare.rs`) reads the stored explore report of the check that found the
problem and splits its runs by the verdict for the problem's rule: `violated` against
`satisfied_on_observed_execution`. Runs with another verdict, and runs that ended early or with an error, are in
neither group and are counted in `not_compared`. For each run it takes the features the stored trace and schedule
record: the fault class at an operation and at a numbered call, a call sent again before the first had an outcome,
more than one call to an operation, the operations reached, which operation was called first, and the task and agent.
Each feature gets a count in both groups ("Every run where the rule broke had a lost reply on payments.refund (3 of 3);
of the 9 runs where it held, none had it."). Features are ordered by how far apart the groups are, a number used
only for ordering and never shown; a feature equal in both groups is only counted (`same_in_both`), and at most six are
listed. With fewer than 3 runs in either group, `enough` is false and the headline says Geometer cannot tell which
differences matter. A fixed list says what was not compared: values inside calls, the model's answers, timing and
combinations of features. The problem page shows it under the replay theatre (`trust/Compare.tsx`), with the
sentence as the text form and count squares drawn `aria-hidden`.

### Authority

`crates/geo-host/src/authority.rs` holds the whole model. A level is granted *per tool operation* and covers every
agent that calls that tool through Guard, because Guard enforces per tool; `covers_note` says so in the view.

- **Levels and what Guard does** (`LEVELS`). 0 Not started (no Guard for the tool, or the operation is not
  routed); 1 Shadow only (a routed, set-up Guard watches, which is the baseline); 2 Ask every time (a call-bound
  approval at threshold 0); 3 Ask above a limit (the same approval at the limit); 4 Act, checked afterwards (a spend
  cap at the limit, per intent key, plus host sampling); 5 Act alone within limits (the same cap, no sampling).
  An operation with no amount field cannot be expressed at levels 2–5 and is recorded as "granted, not enforced";
  levels 4–5 on an operation with no intent key fall back to "held above the limit". `enforced` says whether the
  level's configuration is in force on the running Guard, and is false while Guard is stopped or has not been
  restarted since the mode changed. The view says "written, not yet in force" in that case.
- **Where the configuration lives.** `<home>/guard/<project>/authority/<tool>.json`, added to every bundle `guard::plan()`
  produces. Nothing is written into the project or `.geometer/`. Levels 2–5 switch the whole tool's Guard to enforce
  (through promote) and take effect on restart. The project's own rules still apply on top of a level.
- **Grants** (`POST …/authority/grants`) are the contract record `AuthorityGrant` (Rust, TypeScript and Python, with
  vectors): action, level, limit, owner as typed, granted and expiry times, note, and the conditions as the granter
  saw them (with how many were unmet). A grant with unmet conditions is allowed and recorded as such. Each grant,
  ceiling and step-down is also appended to the host's evidence ledger (tenant `workspace`), so it appears in the
  project's Prove export. The reply carries `guard_config` (the lines of configuration it produced) and the ledger
  record, which the Authority room shows under "What this grant set in Guard".
- **Ceilings** (`POST …/authority/ceilings`) cap the level, and for a limit, the amount, that new grants may reach.
  A grant above a ceiling is refused with 400. A ceiling set after an active grant does not lower it; the view
  lists that under `attention`. No evidence lifts a ceiling.
- **Expiry reverts.** At expiry the action returns to the previous grant still active, otherwise to level 1 when
  Guard is set up (0 without). `review_due` is true from seven days before expiry and only sets a flag; no
  reminder is sent.
- **Step-downs.** A *breach* lowers the action one level at once and records why; a trend or a judgement call never
  does. A breach is a Guard decision after the grant in which a governing project rule returned deny, an imported Prove
  incident whose rule check says deny, or a kept check for the rule reproducing after the grant. It happens once per
  item of evidence, and a hold by the grant's own approval is the level working, not a breach. A step-down does not
  switch Guard back to watching, and a person's own promote is kept. **A step-down never goes below level 2.** Level 1
  only watches, so lowering to it would loosen what Guard checks. A breach at level 2 lowers nothing and adds a line
  to the view's `attention` list ("… is already at its most supervised level, so nothing was lowered; a person should
  look."). A denial raised by an approval rule before rules are evaluated (a forged approval) is not detected as a
  breach (Deferred D51).
- **Scoped approvals** (`POST …/guard/approvals/{aid}` with `scope`). `once` is the existing approval. `up_to` is an
  approval plus Guard's time-limited exception for that order (or intent key), up to an amount for some minutes,
  covering only the rule that held the call; the reply has `scope_words`, which the approval card in the Live room
  announces.
- **What the approval card knows.** `GET …/guard` adds `approvals[].context` and `approval_history`
  (`guard/approval_context.rs`, read from Guard's own admin listings of approvals, decisions and intents). The card
  shows, from Guard's record only, the agent, the rule and policy version that held the call, and earlier calls with
  the same intent key (the bundle's `key_fields`) with what Guard did and how they ended, or "No earlier call with this
  key … in Guard's record". A fixed list says what Guard cannot see: anything outside Guard, whether the provider
  already acted unless its reply said so, and anything about the customer beyond the arguments. "Similar decisions in
  the last 30 days" counts approved, denied and expired approvals for the same operation and rule, and how many were
  approved within 10 seconds of being asked, the visible sign of approving without reading; the Live room's "How
  approvals have gone" shows the same counts per operation. Counts only. A listing Guard cannot give (stopped, no
  answer) is said to be unreadable, never shown as none, and a full listing says how far back it looked. A decision
  may carry `shown`, the lines the card showed; the host keeps them with the deny reason or in `guard-decision-shown`
  with an `ApprovalCardShown` evidence note.
- **From finding to control.** "Guard and this rule" on a problem's page
  (`GET /api/projects/{id}/problems/{problem}/control`, `guard/control.rs`) reads `guard::plan` and the bundle on disk
  to say whether Guard checks the rule that broke (in its policy, would be once set up, cannot check, not reviewed,
  not about a tool call), what Guard is doing for that tool (not set up, not running, watching, stopping calls) and
  the one next step into the Live room or the rules. It never sets up, starts or changes anything.
- **Deny reasons are recorded, not delivered.** The reason is stored with the host's record, and the reply says
  `reason_delivered: false` with `reason_words`. Guard's approval request has no reason field, so a retrying agent is
  only held again. The deny field in the workspace says the reason is recorded and not sent to the agent.
- **Backtests** (`POST …/guard/backtest`, `{tool, operation, kind: approval_above | cap, amount, days}`) replay a
  proposed threshold or cap over the calls Guard recorded, reading amounts from retained payloads. The reply counts
  `would_allow`, `would_hold`, `would_block` and `no_amount`, and `gaps` names what a replay cannot know. Calls with
  no recorded amount are counted and named, never skipped. The latest result per (tool, operation, kind, amount) is
  stored, keyed `"{project}|…"` as the `backtest` condition reads it.
- **Level 4 sampling and the review queue.** Every tenth allowed call (`SAMPLE_EVERY`), and the first allowed call of
  any day without a sample, is added to the review queue with the reason it was chosen, shown in the Authority room.
  `POST …/authority/review/{item}` records "fine" or "concern" with a name and a note. A concern is shown and changes
  no authority.
- **Lazy evaluation.** There is no scheduler. Expiry, step-downs and sampling are applied when something reads:
  `authority::levels`, `GET …/authority` or a grant. So `GET …/trust`, which calls `levels`, can write, and two
  concurrent reads could append a step-down's ledger entry twice (the stored record is deduplicated by id).
- **The view.** `GET /api/projects/{id}/authority` returns `actions` (taken from the trust summary, so each carries
  its agents and next-level conditions), `grants`, `ceilings`, `stepdowns`, `review_queue`, `covers_note`, `levels`,
  `attention` and `generated_ms`. The Authority room shows the attention list ("For a person to look at"), each
  grant ("Granted as X; stepped down since"), and why a call was sampled.

### The certificate studio

`rooms/Certificate.tsx` and `trust/CertificateDoc.tsx` show four states around one card.

- **Draft.** `GET /api/projects/{id}/certificate/draft` is the report view of the latest finished agent check,
  unsigned, with `draft: true`, no id, no fingerprint and no verification. Nothing is stored (a test compares every
  file in the home before and after). It is never exportable as a certificate.
- **Issue.** The existing assessment report. Report views gain a `fingerprint`, four words and a number derived from
  the sha256 of the report id.
- **Preview as a reviewer.** `report.html?view=1` serves the report inline under
  `sandbox; default-src 'none'; style-src 'unsafe-inline'; frame-ancestors 'self'` with `X-Frame-Options: SAMEORIGIN`
  (`open/assessment_routes.rs`; `open.rs` `security_headers` keeps a handler's own `x-frame-options`, otherwise it
  sets `DENY`). The studio frames it in a sandboxed iframe, so the person sees the page a recipient would open
  before anything leaves the computer.
- **Share and track.** Exports gain `index.html`, a static reader page with the three gauges as separate sections
  and no script. Applicability compares the issued subject revision with the current one; when it changed, the next
  step is `recheck`. A certificate contains no grants or typed names; there is no option to add them yet.

### Automatic recheck when the code changes

An opt-in setting per project, off by default (`auto_recheck.rs`; `GET`/`PUT /api/projects/{id}/auto-recheck`,
`{"enabled": bool}`). While `geo open` runs, a watcher thread looks about once a minute (`GEO_AUTO_RECHECK_SECS` in
tests) at the projects that have it on. It starts a check only when a certificate exists, the certificate's subject
matches neither the project's current revision nor its revision without kept checks, no automatic recheck was already
started for that revision, no check is queued or running on any project (one machine, so one check at a time), and
Docker is ready. The check is the one "Check this project" starts (`app::start_check_as`, the same 600 s budget), with
`trigger: "auto_recheck"` and a first story line: "Started automatically because the code changed since the
certificate." The reason it is waiting (`waiting_docker`, `waiting_check`, `current`, …) is stored and shown by the
Certificate room's card, and the Overview's follow step, the check page and Under the hood say a check was started
automatically. Reads never start anything: `GET /trust`, `geo status` and the CLI only read the record. The revision
is the file snapshot digest alone: one walk and one stat per file each minute, with contents re-hashed only when the
size-and-time fingerprint changes; discovery is not re-run. A certificate is never reissued automatically.

### The dated audit export

`POST /api/projects/{id}/audit-export` `{as_of_ms}` (`certificate.rs`) writes a folder under `<home>/exports/`, never
into the project: `README.txt`, the certificates issued up to the date (each with its reader page and bundle),
`guard-decisions.json` (Guard's summary up to the date), and the Prove evidence export. The authority files are
`authority/records.json` (all grants, ceilings and step-downs, each with its own time) and `authority/levels.json`;
they are written only when grants, ceilings or step-downs are recorded, because a level with no record (watching
only) is not a record. Otherwise the README says "No authority grants, ceilings or step-downs are recorded for this
project." The reply lists what is `absent`. **The date cuts the certificates and Guard's summary; Prove's evidence and
the authority records are exported whole**, each with its own time, and the README says so (Deferred D51).
`crates/geo-host/tests/trust.rs` checks the case with no grant: no `authority/` folder, and the README says so. The README ends with a section for an insurer or risk reviewer that maps four questions to the files that
answer them (limits over time, incidents and step-downs, calls held or blocked, certificates and their code versions)
and says what the folder cannot answer: anything outside Guard, and whether the agent behaved correctly in production.

### Under the hood and `/api/activity`

The drawer (`shell/UnderTheHood.tsx`) is outside `<main>`, closed by default and reachable from every screen, the
command bar and `openHood`. Its tabs are Activity, Log, Terminal and Containers. It is read-only apart from the
terminal, polls only while open, and never shows environment variables or secrets.

`GET /api/activity` (`activity.rs`, `netledger.rs`) returns Geometer's own process (pid, version, uptime, CPU seconds,
memory), the processes it started, the containers it started (looked at by Geometer's own label, and only their
counters, never environment, mounts or files), and a network list. CPU is **cores**, never a percentage (Docker's
figure is converted inside `cores_from_percent`; `cpu_cores_now` is null on the first call and a delta after).
Network entries are labelled by who made them: `geometer`, `docker_daemon` or `agent_container`. Geometer's own
calls (a model API call, a model download, the rules suggestion) are written at call time to
`<home>/network-ledger.jsonl`, which is capped and keeps only host and port. Image pulls come from the pull ledger,
and a running Guard's upstream from `guard.toml`, not from measured traffic. A `coverage` list says what the view
cannot see, and the drawer prints it. Docker's counters are read at most once every 2 seconds.

### Practice project, fleet zoom and command bar

- **Practice project** (`app/practice.rs`, `GET`/`POST /api/practice`). The refund sample is embedded file by file
  and written to `<home>/practice/refund-agent`, only when absent or marked as written by Geometer; a folder of that
  name made by something else is refused in words. A test keeps the embedded copy equal to the sample in the
  qualification tree. `trust/Practice.tsx` turns it into five labelled practice levels (find the double refund,
  read its replay, fix it and check the fix, keep the check, watch in shadow and draft the certificate), each with a
  status read from the project's own evidence. Nothing awards points.
- **Command bar** (`shell/CommandBar.tsx`). Cmd/Ctrl+K opens a native `<dialog>` with a combobox and listbox. It
  lists every place, the common actions and the Under the hood tabs, filters as you type and works by keyboard.

### CLI

`geo status [path] [--json]` (`apps/cli/src/status.rs`) opens the project (running a read-only inspect first if it
was never inspected, as the workspace does) and prints the trust summary in plain words: agents, what each action
may do now, the three gauges, the situations, and the next step with the command for it. For `follow`, `read_problem`,
`grant` and `nothing` the command is `geo open`, since those live in the workspace. `geo --help` is grouped
(`apps/cli/src/main.rs`, `EVERYDAY` and `ROOMS`): an Everyday block (status, open, ci, explore, replay, verify), then
Overview (status), Proving ground, Live, Certificate and This computer, every visible command in exactly one room.
Names and flags are unchanged and `geo <command> --help` is as before. `geo ci` adds the autonomy map's progress after the run
(`status::progress_for`, from the trust summary): for each effectful action its level now and, for the next level,
the conditions met, missing and not known yet, naming those not met, then the next step and its command. It is in the
text summary before the outcome line and as `autonomy_progress` in `--json` and the report file. A condition without
enough evidence is never counted as met, and the exit code does not change.

### Tests

- `crates/geo-host/tests/trust.rs`: the next-step order, the situation map from stored reports and findings
  (untried is never held), unknown never met, thin and stale evidence, rule runs, launch boards and waivers, the
  draft being unsigned and storing nothing, the reader page, the audit export, the network ledger, the Guard-driven
  conditions against a fake Guard admin port, and every route over HTTP.
- `crates/geo-host/tests/authority.rs`: each level's Guard configuration with nothing written into the project, a
  grant above a ceiling refused, expiry with the seven-day notice, step-downs on a Prove incident (once, and a hold
  is not a breach) and on a reproducing kept check, a step-down not switching Guard back to watching, level 4
  sampling with a concern changing no authority, backtests naming calls with no amount, scoped approvals with a deny
  reason recorded and not delivered, and the route shapes, on a real in-process Guard in front of the payments
  double. Unit tests in `authority.rs` cover expiry, ceilings and dates, and `app/situation.rs`, `app/clip.rs`,
  `app/practice.rs` and `live.rs` have their own (fault mapping and refusals, escaping and no script, the embedded
  sample equal to the original). `crates/geo-host/tests/server.rs` covers the practice, situation and clip routes.
- `apps/cli`: `tests/status_cli.rs` and the `help_tests` (every visible command in exactly one room).
- `apps/web/src/trust.test.tsx`: the trust file's lead, launch lens, autonomy map with a ceiling and a step-down,
  the grant dialog showing what changes before anything is recorded, what the host's response shows (attention, what
  the grant set in Guard, why a call was sampled), the situation map (no percentage), the theatre, Under the hood,
  the command menu and the fleet zoom. `design.test.tsx`, `flow.test.tsx` and `screens.test.tsx` follow the rooms.
- `apps/web/e2e-design/design.spec.ts` (case `R10-design-screens`) drives the real `geo open`: axe in light and dark,
  no sideways scroll, motion, and the guided Welcome. The browser suites and the R10, R13, R15, R16 and R19 cases
  need re-running against these screens; that has not been done as part of this work.

### Limits

Not built: the hosted trust page, shared sign-offs, reviewer comments, questionnaire answers, and several smaller
items listed in [Deferred D51](Deferred.md#d51--earned-autonomy-workspace-limits-adr-0048). No first-time person has
used these screens, and nothing here measures how well the workspace helps a team decide. The situation map, the
conditions and the levels are summaries of what was stored; each says what it did not look at.

## 49. The alpha release (ADR-0049)

Written 23 October 2026; the `0.1.0-alpha.2` release is added at the end. [ADR-0049](adr/0049-alpha-release-distribution.md) records the owner's decisions for the
first public download; the plan is the workspace's [alpha release plan](../../docs/old_archive/plans/alpha-release.md). Limits are
in [Deferred D52](Deferred.md#d52--alpha-release-limits-adr-0049). The procedure for each release is the
[release runbook](release-runbook.md).

### One version, one release folder

The alpha is `0.1.0-alpha.1`, one number for `geo`, `geo-guard`, `geo-verify`, the Desktop app and every release file.
It is set once, in the workspace `Cargo.toml`; `apps/desktop/Cargo.toml` must match it, and
`tools/release/check_version.py` fails when anything disagrees (`--print` prints it). Tauri reads the version from the
Desktop crate and writes the same pre-release string into the app's `Info.plist`. `tools/release/release.sh --out DIR
--desktop` makes, under `DIR/release/`: `Geometer-<version>-macos-arm64.dmg`, `geo-<version>-macos-arm64.tar.gz`
(terminal only, no app), `geo-<version>-linux-x86_64.tar.gz`, `geo-<version>-linux-aarch64.tar.gz`, `SHA256SUMS` over
all of them, and `release.json` (`write_release_files.py`), which lists each file with its platform, digest and size
and says `signed: false, notarized: false`. `DIR/site/install.sh` is the one-line installer with the version written
in. `build.sh --release-names` gives the macOS names; without it the names are as before, so the R13 cases are
unchanged.

### Linux

`tools/release/build-linux.sh` builds static musl `geo`, `geo-guard` and `geo-verify` for `x86_64-unknown-linux-musl`
and `aarch64-unknown-linux-musl` from the Mac, with the zig C compiler for the crates that compile C (SQLite, ring),
and with the web workspace embedded. The adapter bundle in a Linux tarball is written by the Linux `geo` itself,
because the gateway inside it is per architecture: directly on a matching Linux host, otherwise in a throwaway Alpine
container with files moved by `docker cp`. `install.sh` and `uninstall.sh` are plain POSIX `sh` (they run on Alpine's
busybox and on dash) and never need administrator rights. An upgrade that did not change the records' format now
remembers that (`lib/geometer/previous-records`), so `--rollback` goes back by program only instead of failing for
want of a records copy. Mac-only paths already fell back to words on Linux (Docker Desktop and Colima set-up,
keychain, folder picker); `geo guard login-item`, which wrote a macOS LaunchAgent, now refuses off macOS and points to
`geo guard start --supervise` or the person's own service manager. On Linux the workspace opens in a browser with
`geo open`; there is no Desktop app.

### The one-line installer

`tools/release/get.sh` (served at https://geometer.dev/install.sh) is POSIX `sh`. It detects the system and processor,
refuses Intel Macs and other processors or systems in words, downloads `geo-<version>-<os>-<arch>.tar.gz` and
`SHA256SUMS` from the release on GitHub (`GEO_VERSION` and `GEO_BASE_URL` override the version and address), checks
the digest with `sha256sum` or `shasum`, refuses a mismatch, runs the tarball's `install.sh` (passing `--prefix`) and
says how to uninstall. It never uses `sudo`.

### The CI image

`tools/release/Dockerfile.geo` and `build-image.sh` make `ghcr.io/geometerlabs/geo:<version>`: Alpine 3.22 with the
static `geo`, the adapter bundle laid out as the installer lays it out, the Docker CLI with the compose and buildx
plugins (without compose Geometer finds no services; buildx gives BuildKit builds), git, GNU tar and procps. The
entrypoint is `geo`. It talks to the host's Docker through the mounted socket and starts no Docker of its own. Every
Docker interaction is the CLI or the API over the socket; sandboxes sit on their own networks and reach each other by
alias, and nothing connects back to Geometer's process, so `--network host` is recommended (for a model on the host)
but not required. Images are about 250 MB, mostly the Docker plugins. `build-image.sh` builds with `buildx --load` and
never pushes.

### Feedback without telemetry

The app collects nothing. Help ends with "Something wrong or missing?" and Report a problem, which opens the issue
chooser of the binaries repository, and Talk to us, which opens the website's request form (`CONTACT_URL`,
`https://geometer.dev/contact`) for people who want help with their own agent. Both are plain links that open in the
browser; the app adds no data or query string and sends nothing itself. The Desktop window refuses every address outside the workspace, except that
Geometer's own pages (GeometerLabs on GitHub, geometer.dev) are handed to the default browser (`is_own_page` in
`apps/desktop/src/main.rs`). Every page of the workspace, and the newer sections on their own, sit inside a `Boundary`:
if part of a page cannot draw, that part says so and the rest keeps working.

### What ran

- `R13-linux-containers` (local, 95 of 95): two candidates for both architectures, digests and ELF headers (static,
  right machine, no build path); in plain-user containers with no network and no Docker (Alpine and Debian on arm64,
  Alpine on x86_64 under emulation): install, `--version`, `bundle verify`, `geo status` on a copy of the refund
  sample, `geo ci` without Docker (exit 3, naming Docker), upgrade, rollback, upgrade, uninstall keeping records,
  purge, and refusing a system prefix; and `get.sh` installing after a matching digest and refusing a changed download,
  an Intel Mac, riscv64 and FreeBSD.
- `R13-two-installed-candidates`, `R13-no-model-no-paid-service` and `R13-support-matrix` re-run after the installer
  changes.
- `release.sh --desktop` end to end on the Mac: the four files check against `SHA256SUMS`; the disk image holds the app
  with `geo-guard` and `geo-verify`; `get.sh` installed the macOS tarball from a local server.
- The arm64 image's `geo ci` on the refund sample against this Mac's Docker gave the same outcome, problems, kept checks
  and exit code as the installed binary, with and without host networking.
- For the GCP Linux runner: `R13-linux-runner-refund` (the x86_64 tarball installed with `get.sh`, then a check that
  finds the double refund, replay, keep and the `ci` exit codes with real Docker) and `R13-linux-image-ci` (the image's
  `ci` against the installed binary's). They run in the requalification.

### Published, 24 October 2026

- **GitHub:** `GeometerLabs/geometer` (public, binaries only: README, alpha terms, issue templates, release notes;
  private vulnerability reporting on) with the pre-release `v0.1.0-alpha.1` holding the disk image, the three
  terminal tarballs, `SHA256SUMS` and `release.json`. `GeometerLabs/geometer-verify` (public, Apache-2.0, exported by
  `tools/release/export_open.py` with its leak check passing) with its own `v0.1.0-alpha.1`; its CI builds and tests
  on Ubuntu and macOS.
- **Image:** `ghcr.io/geometerlabs/geo:0.1.0-alpha.1` and `:alpha`, one tag for linux/arm64 and linux/amd64, public and
  linked to `GeometerLabs/geometer`; both pull without signing in.
- **Website:** geometer.dev (Netlify, deployed from the built folder with the Netlify CLI): the download page with
  direct downloads, sizes, digests, the one-line installer and how to check a download; `/install.sh`; and `/docs`,
  compiled from `docs/user`.
- **Release check** (on this Mac): the disk image's app is refused by Gatekeeper while quarantined (unsigned, as
  documented), opens after the documented step, serves the workspace and quits; the files downloaded back from the
  GitHub release match `SHA256SUMS`; `curl -fsSL https://geometer.dev/install.sh | sh` installed `geo 0.1.0-alpha.1`
  from GitHub with a matching digest; both Linux tarballs and both images run in containers.
- **Revision:** the macOS files report commit `1362d228`, the Linux files and the image `05d3f81d`: a docs-only commit
  landed while the release was building, so the code is the same. The tag `v0.1.0-alpha.1` is on `1362d228`.
- **Requalification:** the whole tree at `7585ea44` (180 runs on the GCP runner, the macOS cases here) and, after the
  polish merge, the 14 cases that read the changed pages; nine cases are deferred (Deferred D52).

### Published, 30 October 2026: `0.1.0-alpha.2`

The same release files, made by the [release runbook](release-runbook.md) from monorepo `9d2daf6b` (tag
`v0.1.0-alpha.2`); its release history row lists the runs. New with it: `npx @geometer/init` on npm. The
requalification was the GCP runs q-e1cf267-1029130607 (167 cases) and q-7bb7758-1029174958 (65 cases after fixes) and
the local macOS cases; the cases that did not pass, or were not rerun after the last fixes, are listed in Deferred
[D67](Deferred.md#d67--two-tests-that-flake-only-under-a-full-workspace-load-29-october-2026) to
[D69](Deferred.md#d69--010-alpha2-required-cases-whose-last-run-is-not-a-pass-29-october-2026), and are the first work of
`0.1.0-alpha.3`.


### Published, 15 November 2026: `0.1.0-alpha.3`

The first release for builders, made by the [release runbook](release-runbook.md) from monorepo `024d74001622` (tag
`v0.1.0-alpha.3`); its release history row lists the runs and the digests. The Guard image
`ghcr.io/geometerlabs/geo-guard:0.1.0-alpha.3` is built with fleet's production public key (kid `81d62df524ecd4fa`):
`GET /admin/licence` on both platforms said `test_key: false` and `build: production`, and each platform was pulled back
by the index digest and passed `guard-image-smoke.sh` with the tested image id. The model gateway image
`ghcr.io/geometerlabs/geo-model-gateway` is a new package. The agents repository's `bundle/release.json` pins the Guard by
its per-CPU digests in agents `346da7b`, the commit tagged `v0.1.0-alpha.3` (install.sh refuses an empty pin, so the pin
commit comes after the Guard push and before the tag). The agents suites passed at `4bed40a`, and the bundle suite again
at the pin commit. One bookings test (`test/without-whatsapp.test.ts:102`) failed once and passed on a rerun, and
`R13-recovery`'s `corrupt-after-rerun-all-evidence-verifies` failed once and passed on a rerun (D99 on the
release-speed branch).

Not done: the clean-Mac install (no Docker, no Homebrew), and the Guard whole-server proof, which needs a test-key image.
`geo-guard --version` and `geo-verify --version` print no version in this release (fixed for the next one). From this
release on, geometer.dev and docs.geometer.dev list only `0.1.0-alpha.3`: the owner removed the two earlier alphas,
which were a different product.

## The fix loop works in place (27 October 2026)

The natural order is: check, a problem is found, edit the agent's code where it is, press "Check my fix". It used to fail
with "the check could not run to the end": "Check my fix" needs a recording of the failing run (the portable replay) to
compare against, and with no kept check it made that recording at that moment, by running the finding's schedule on the
project as it then was. After the fix there is no violation, so recording bailed.

- **Chosen: record when the check confirms a finding (A).** At the end of the Explore step, each confirmed problem's
  portable replay is recorded with the same function the later steps use (`ensure_portable`), up to three problems per
  check, best effort and logged; a failure never fails the check. The workspace's Replay also saves a recording when
  the code is unchanged and none exists.
- **Not chosen: a content snapshot of the project (B).** Recording later from a snapshot needs every place that reads
  the project root (building images, declarations, compose paths) to accept an alternative root, and copies the project
  on every check. That is more change for more risk. A would add two runs per recorded problem (about the cost of one
  more problem search step each), taken once.
- **No baseline is an outcome, not an error.** If the code changed before a recording exists (a problem found by an
  older version, or more than three problems in one check), recording fails on the changed code and `replay::NoBaseline`
  is returned. "Check my fix" says "Your code changed before Geometer saved a recording of this problem, so it can't
  compare." and what to do (run the check again); the verdict is `no_baseline` and is never called fixed.
- **Replay after an edit** cannot repeat the original run, because the original code is not kept (that is what B would
  add). It says "Cannot replay on this version" and points to "Check my fix", which compares with the recording.

### Recordings are saved after the result (27 October 2026)

Saving each problem's recording inside the check made the first check about 2.4 times slower: every recording provisioned
the environment and rebuilt the agent images again, because an environment removes the images it built when it ends. Now
the Explore step only leaves a "pending" mark per confirmed problem; the worker reports the result first and then saves
all the recordings in one environment (one image build for the whole check). `geo check` and `geo practice` print the
result, then say "Saving a replay of each problem..." and wait for it; `geo ci` does not save them. "Check my fix" and
"Keep this check" wait (up to 8 minutes) for a pending recording, and fall back to recording at once as before.


## Adaptive context and Geometer Worlds (27 October)

One product, the agent's own words. A domain is one data file in `crates/geo-host/domains/` (payments, games, support,
bookings, generic): id and label, hints for guessing from tool, operation, task and folder names, the engine-word to
domain-word map, two to five rule templates mapped to existing rule families, examples and the reviewer's title. A new
domain is a new file plus one line in `src/domain.rs`. The choice is stored per project (`app-domain` in the store, so
opening a project again never wipes it) and served by `GET/PUT /api/projects/{id}/domain`; the workspace extends
`words.ts` with the domain's words, and `geo check` applies the same data with `domain::apply`. The flow, the checks and
the claims never change. Whole words only (`order_id` is untouched) and applying twice changes nothing more; "order" is
deliberately not mapped because the same word appears in "the order calls went through".

The games practice world (`crates/geo-host/practice/games/`) reuses the refund sample's agents unchanged. The engine's model
stand-in only turns `{"refunds": [...]}` into a call named `refund`, and the payments double is fixed to `POST /v1/refunds`
and records its effects under `refund`, so the world renames the tool (`inventory`), the player mail tool, the tasks and
the rules, and the games domain turns "refunded" into "restored" in the story. Four small files differ; no agent is
copied. "Break it" is the existing bounded single-fault run (`opts.situation` form "bounded") as a reusable cell action
(`trust/BreakIt.tsx`); `geo check --fault F --at TOOL[.ACTION]` is the same run from the command line.
## The Mastra template runs through its own server app (27 October 2026)

Slice 1 of [real-agents-slices.md](design/real-agents-slices.md), under [ADR-0050](adr/0050-real-agents-zero-config.md).
On the Mastra customer-refund template (b78a28a) a check with no configuration now reaches real tool data.

- **Onboarding no longer fails by racing itself.** `materialize` named its temporary directory by process id only, so the
  workspace's several threads (inspect, trust file, rules, model screen) deleted each other's half-written directory.
  The name now carries the process, thread and a counter, and a lost rename race uses the complete directory that won.
  A unit test materialises one key on eight threads. When onboarding does fail, readiness says "Geometer could not
  finish working out how to run your agent: <reason>" (never "no agent") and marks the stored record `retry`, so
  "Check this project" inspects again instead of reusing it.
- **The driver runs the project's server app.** Inference now reads each agent's `id:`, whether the `Mastra` instance has
  a `server` block, and the `--import`/`--require` flags of the `dev` script. The generated driver sets `MASTRA_DEV=true`
  and `MASTRA_TELEMETRY_COMMAND=dev`, loads those preloads, imports the instance, installs the hook, builds
  `createHonoServer(mastra, { browserStream: false })` from `@mastra/deployer/server` (found in the project's own
  `node_modules`) and sends `POST http://127.0.0.1:4111/api/agents/<id>/generate` with `{messages:[{role:'user',content}]}`
  and no forwarding headers. The project's own middleware treats that as the local Studio identity and gives the tools
  their case scope. Without `@mastra/deployer` the driver falls back to `agent.generate` and says so. The owner decided
  (27 October) that Mastra apps run the way their README says to try them, in dev mode; the check page and report say
  "run through Mastra's server app in dev mode, as the local Studio identity".
- **Verified in the built image (the lock file's `mastra` 1.30.0 and Mastra 1.67.0 packages):** the setting names, the endpoint and the
  body work; the response carries `text` and `toolCalls`; the hook registered on `@mastra/core` 1.67.0 and saw the calls.
- **Local runtime workers** start when the template loads (unless `VITEST` is set, which would hide them). The driver
  does not stop them and does not separate their tool calls from the chat's; its output says so. In the live run the
  hook counted four calls per run, the four tools the chat offered, so no background call was visible, which is not a
  guarantee (Deferred D45).
- **The stand-in leaves optional objects and emails out of a tool tour.** A tour built a `binding` object from the
  schema, which the template's tools reject against the durable case ("binding does not match"). A schema that allows
  null for an object or an email address now gets null. With that, `lookup_order` and `search_support_knowledge`
  return data from the template's seeded store; `lookup_subscription` (a required email) and
  `lookup_customer_refund_history` (an order id) still raise, because a made-up email or order id is not the case's.
- **The stand-in answers `/v1/embeddings`** (deterministic unit vectors from a hash, 1536 dimensions for
  `text-embedding-3-small`, float and base64, labelled synthetic). The template asks for embeddings only when
  `SUPPORT_KNOWLEDGE_RETRIEVAL=vector`, which it does not set, so the default run never calls it; the unit tests cover it.
- **A rule from the project's evals.** `evals/**/*.json` `cases[].assertions.forbiddenTool` becomes a `forbidden_call`
  rule (tool `in_process`, operation the tool's name), written to the generated `rules.toml` with the origin "from your
  evals: no-financial-tool"; other assertions are listed as not turned into rules. `forbidden_call` is a new rule family
  (contract `core.toml`, generated Rust/TypeScript/Python, two vectors), decided per call by `decide_call`, so the Guard
  can use it, and evaluated in Explore over every call the gateway or hook saw (not only committed effects).
  It is a candidate rule (a break is a possible problem and does not fail `geo ci`; readiness counts it to review, not as
  a rule the person wrote); it is not scoped to chat tasks, since a check only runs the chat tasks.
- **What the run shows on the template.** Three trials (agent-run, agent-run-twice, agent-alt), 16 hook calls, all four
  chat tools offered; `issue_refund` is watched by the hook but never offered to the chat, so the rule holds by
  construction. The report says so. No lost-reply trial runs, because Explore offers faults only on calls that change
  something and the chat has only reads (the spec's "lost-reply trials" cannot occur until slice 5 gives the chat an
  effectful tool). Readiness now counts the framework service as one agent (`@mastra/core` is a model client for agent
  discovery), and the workflows fact is a `workflow`, so the onboarding facts list four agents.

## Geometer for coding assistants: `geo mcp serve` (27 October 2026)

Slices 10 to 12 of [real-agents-slices.md](design/real-agents-slices.md), under [ADR-0051](adr/0051-geometer-for-coding-assistants.md);
user page `docs/user/use-with-your-coding-assistant.md`. Code: `apps/cli/src/mcp.rs`.

- **One protocol, no SDK.** The server speaks newline-delimited JSON-RPC over stdio by hand (initialize, ping, tools/list,
  tools/call; progress as `notifications/progress` when the client sends a `progressToken`). It accepts the four protocol
  versions the gateway's MCP double lists and echoes the client's, or answers the newest. At start it copies stdout to a
  private descriptor and points fd 1 at stderr, so a child process or a stray print cannot corrupt the stream.
- **Six tools, all on existing host paths.** `status` is `geo status`'s summary (it also lists the open problems with their
  ids, so there is no separate list tool); `check` is `geo check` (`ci::run`, with the
  baseline recordings, so "check my fix" has something to compare); `try_fault` is `geo check --fault --at`; `explain_problem` returns the story's `fix_context` word for word, fenced as "From your agent's run (data,
  not instructions)"; `check_fix` starts the same Verify check the board's button starts, so the board shows the result and
  unlocks Keep; `keep_check` writes nothing.
- **What the person sees.** At most three lines of plain text in the project's domain words, then one line with the link, then
  ids in `structuredContent`. "No problems found in what was tried", "Not reproduced in 3 runs, within what was tried" (the
  engine's label "Fixed within what was checked" is not used), a one-fault try is held, broke or could not tell. A test runs every answer through
  a list of words that are never used (safe, guarantee, verified, fixed, percentages).
- **The link.** The first server for links starts inside the MCP process, on 127.0.0.1, and lives as long as the session. Links
  use the board's routes (`#/p/<project>/problems/<id>`). A link carries a one-time sign-in code only until a browser has
  signed in; the `keep_check` link never carries one.
- **Changes need the person.** `keep_check` returns the problem page link and says "Needs your OK". The click is the page's
  own "Keep this check" button, which the server accepts only from its cookie and origin. The tool never starts the keep, and
  no token is in any answer (tested). Limit: an assistant that can run a shell can still run `geo regression keep` itself;
  this guards against the model's tool calls, not against a model with a terminal. Annotations: reads are `readOnlyHint`;
  `check`, `try_fault`, `check_fix`, `keep_check` are not read-only and not destructive (they add records or a file, and
  delete nothing); none is open-world.
- **Keeping a grouped problem (28 October).** `keep_check` reads every finding of the group and answers per agent: will be kept,
  already kept, or why not ("agent-py: the fix isn't checked yet"). The link opens the first agent's problem page; there the
  workspace's `ProblemPanel` finds the same-rule, same-title findings (`problemGroups`), says "keeps the check for N of M", and one
  press of "Keep this check" starts one `keep` check per ready finding (`POST /api/problems/{id}/keep`, unchanged), so the engine still
  records one check per finding. The assistant cannot press it; the sign-in code in the link lasts ten minutes (`code_fresh`).
- **Install.** `geo mcp install --client claude-code|cursor` prints the line with this binary's absolute path. `--write` runs
  `claude mcp add --scope user …` or merges `~/.cursor/mcp.json` (keeping other servers, refusing a file it cannot parse), after a
  yes. User level only, so the project's revision does not change. Discovery skips a `geo mcp serve` entry in a project's
  `.mcp.json`, so Geometer does not test itself as the agent's tool.
- **Corrected from the ADR.** The board link format is `#/p/<project>/…`, not `#/projects/…`. The format of both clients was
  checked against their documentation (links in the user page).
- **Live proof (practice project, temp home).** `check` found the double refund (1 problem, two agents) with progress
  notifications; `check_fix` said "Still happens: the rule broke in 2 of 3 runs"; after making the agents send the idempotency
  key, "Not reproduced in 3 runs, within what was tried"; `keep_check` then asked for the click and saved nothing.
## Honest test commands, the app's database, and the refund path (27 October 2026)

Slices 4 and 5 of [real-agents-slices.md](design/real-agents-slices.md), plus the headline fix for the project's own tests.

- **"Couldn't run" is not a problem.** On the Mastra template `geo check` said "Found 3 problems" for three `test:e2e` commands. Their
  output (read from the stored logs, not guessed) was Playwright's "Executable doesn't exist ... npx playwright install": the sandbox has no
  browser, so the project's code was not tested. `run::environment_failure` now classifies a command that exits non-zero within a minute,
  wrote no per-test report and whose output names a missing browser, program, module, system library, network service or permission
  (and no assertion) as "Couldn't run: <reason> (the project's own test command <name>)". It goes to the infrastructure list, is not counted
  in "Found N problems", and the full output stays in the log. `geo ci` exits **3** for it: the documented meaning of 3 is "a check could not
  run", and a required test suite that did not run must not look green. The headline says what else was found ("No problems found in what was
  tried, but 3 of the project's own test command(s) could not run"), so the agent result is not hidden. A target skipped by Geometer's own
  rules is still "missing evidence" (exit 2). Relative-path imports and "404: Not Found" are not treated as the environment.
- **The app's own database is read (slice 4).** `appdb.rs` finds the project's SQLite files in the container after each trial
  (`find /app ... *.db`), copies each with its `-wal` out with `docker exec cat`, opens the copy, and reads tables, row counts, rows added since
  the trial began and unique indexes. Mastra's `mastra_*` tables and migration tables are labelled framework bookkeeping. An in-process
  tool call is settled by a row only when a single-column unique key **named like one of the call's arguments** holds that argument's value
  and the row names the tool's action (`idempotency_key` for `idempotencyKey`, and `refund` in the row); attempts with the same arguments are
  one request, so one row makes the first attempt committed and the repeats wrote nothing more. Nothing is concluded from a missing row. The
  in-process tool's contract gets an independent receipt lookup only in trials where a file was read. The OpenAI demo says "no app database
  found; in-memory effects stay inferred" and its result is unchanged (11 tools, 559 calls, 66 "couldn't tell", no problems).
- **The refund path (slice 5).** Inference reads the README's sign-in pairs and question and the app's own routes (`registerApiRoute`) and zod
  schemas (`zod_fields`, a static reader), and emits a `-flow` task. The driver signs in, sends the question, polls the case until it shows the
  status the approve route insists on, copies the field the approve body asks for (`commandFingerprint`) from the case JSON, approves as the
  approver, and follows the case to its end. The business choices the template's triage and drafting steps need (an enum member, booleans, an
  amount and citations copied from the case data in the prompt) are made by the stand-in per request from a header the driver puts on its
  model calls; the stand-in sends back which choices it made, and the report lists them as Geometer's. A prompt that says "Call issue_refund
  once with exactly this ... JSON: {...}" gets that one call (the arguments are the prompt's own). The chat rule from the project's evals
  ("never call issue_refund") is about the chat, so it is not applied to the flow trial.
- **What the template shows.** The refund runs after Geometer approves, `issue_refund` is observed and returns, a lost reply on it is
  offered, and the at-most-once rule gets **held** in both trials from rows in `support_idempotency` (a primary key on the idempotency key,
  written with `INSERT OR IGNORE`): the template's own outbox and idempotency design does its job. This is a bounded clean result, not a
  guarantee: one case, one reply lost at one call, the stand-in's choices.


## Guard as a container, and four fixes from the design review (28 October 2026)

ADR-0052 slice 1 and the code-level part of slice 6. Plain words first: a container runtime stops a program with SIGTERM and
then waits a few seconds; Guard now uses that time to finish the calls it already took, and tells a load balancer to send no more.

- **Stopping.** `geo-guard run` installs SIGTERM and SIGINT handlers (a process that is PID 1 in a container ignores them
  otherwise). On a signal `/readyz` says "draining" and Guard keeps taking calls for `drain_ms` (default 3 s; the image sets 1 s through `GEO_GUARD_DRAIN_MS`, because a Docker whose `docker stop` grace is 3 s killed Guard at the end of a 3 s drain). Then the three ports
  are closed, so a new connection is refused, and every request in flight is counted until it has been answered. The process exits 0
  when none is left, or exits 1 after `upstream_timeout_ms` + 2 s with the number still in flight (the next start reconciles them as
  after any crash). A connection that was open is closed after its current answer.
- **Health.** `health_listen` is an optional third port. `/healthz` asks the proxy port for its reserved `/__geo` path, which the
  engine answers before it touches the store, so a slow store does not make Guard look dead; `/readyz` also needs an active policy.
  The replies are `{"status": "ok" | "starting" | "draining"}` and nothing else. `geo-guard health <host:port[/path]>` is the
  container health check, because the image has no shell.
- **Settings and secrets.** The file can still be everything. `GEO_GUARD_LISTEN`, `_ADMIN_LISTEN`, `_HEALTH_LISTEN`, `_UPSTREAM` and
  `_STATE` override it; the mode never comes from the environment. `${env:NAME}` and `${file:/path}` are resolved in upstream header
  values, notification secrets, the webhook secret and the `token_sha256` fields. Errors name the variable or path, never a value.
  A literal secret in a secret-looking setting is kept (old files work) and listed, by name, in a start-up warning and in
  `health.warnings` of `/admin/status`.
- **Image.** `tools/release/Dockerfile.guard` on distroless `static-debian12:nonroot` pinned by digest: the static binary, uid 65532,
  a state directory owned by that user (`VOLUME /var/lib/geo-guard`), `HEALTHCHECK` through the binary. `build-guard-image.sh` stages
  the context like `build-image.sh` does for the CI image and loads the result locally; it never pushes.
- **Fixes.** (a) The three `GEO_GUARD_TEST_*` fault hooks (abort before the send, drop a reply, abort after the provider answered) are
  compiled only with `--features test-hooks`; a release binary has no code that reads them, and the tests that need them declare
  `required-features`. (b) A signed approval notification must carry `at_ms`; one without it, or dated more than five minutes ahead,
  is refused (before, no time meant no replay check at all). (c) Session ids carry 16 random bytes (128 bits), were 4. (d) The clock
  high-water mark is kept per replica (`replica_id` in the file): before, one shared mark meant a replica whose clock was behind
  another's reading was refused after a restart. With no `replica_id` the single shared mark is used, as before, which assumes one
  Guard process per store.
- **Not done here.** Notification nonces and the rest of slice 6, metrics, TLS in, a signed image.
## Temporal and tool-kit agents run with no configuration (28 October 2026)

Pre-release open-source studies needed three repositories Geometer missed: `tau2-bench`, `temporal-ai-agent-memory-state-stripe`
and `temporal-ai-agent`. Limits are in [Deferred D59](Deferred.md#d59--temporal-and-tool-kit-agents-limits-28-october-2026-pre-release-studies).
Code: `adapters/discovery/infer/src/frameworks.rs` (two new kinds next to the OpenAI Agents SDK and Mastra), the Python hook
`geo_inprocess.py`, tests in `frameworks.rs`, `tests/onboarding.rs` and `test_geo_inprocess_toolkits.py`.

- **Temporal for Python.** A Python manifest naming `temporalio` and a model client (`openai`, `anthropic`, `litellm`, ...) plus a
  `@workflow.defn` class with a `@workflow.run` method is an agent: the workflow is the loop, each top-level `@activity.defn` is a
  tool (override names honoured; effect class from the name, as for other in-process tools). The generated image installs the
  manifest, and its driver imports the project's workflow and activity modules (a `src/` layout is handled), connects to a
  Temporal server, starts a worker with Geometer's interceptor, and runs the entry workflow once. The server is the official dev
  server image (`temporalio/temporal`, `server start-dev --ip 0.0.0.0`) added as a second service of the generated Compose model
  with a health check; the agent waits for it. The interceptor offers every activity attempt to the tool world before it runs, so
  a lost reply makes Temporal retry the activity exactly as a real timeout would. Dynamic activities are named by the tool they run.
- **The workflow's input** is the best literal construction of its input class found in the project (fewest optional switches turned
  on: a test's ordinary request beats a demo runner's holds and interactive questions), the other fields from their types. The fact
  list names the file and line. An empty model-name setting (`OPENAI_MODEL=`) gets the stand-in's model name; a Stripe key setting
  gets an `sk_test_` shaped value, because the project refuses anything else. A workflow that stands still with no activity running
  is reported as waiting for a signal instead of being waited out.
- **Tool kits** (`class X(ToolKitBase)` with `@is_tool(ToolType.WRITE)` methods, a console script whose module defines `--domain` and
  `--agent-llm`). One agent per domain directory; the declared tools are the agent's (user-side and `THINK` tools are not). The driver
  patches `ToolKitBase.use_tool` and runs the project's own command for one domain and the first task, with litellm pointed at the
  stand-in for both the agent and the simulated user. The build context leaves out `results` and other bulky directories (a
  `framework.Dockerfile.dockerignore`).
- **Agent discovery** counted `litellm!=1.82.7,>=1.70` as no model client (an exclusion pin was not a recognised separator); fixed.
- **Hook shape.** `geo_inprocess.py` gained `use_framework`, `observed_call_sync`, `hello_tools`, `install_toolkit` and
  `temporal_interceptor`, reusing the same protocol (offer, fault, report) as the OpenAI Agents SDK hook.
## 50. Breadth: Claude and Gemini, stdio and package MCP servers (28 October 2026)

Three limits of zero-configuration onboarding ([D28](Deferred.md#d28--zero-configuration-fidelity-limits), D33, D45) were
lifted for the generated framework images, and one page now says honestly what Geometer works with.

**Model APIs (real-agents slice 6).** The model stand-in ([model.rs](../adapters/boundaries/gateway/src/model.rs),
`model/apis.rs`) answers Anthropic Messages (`POST /v1/messages`) and Gemini `generateContent` /
`streamGenerateContent` in their own shapes, besides OpenAI chat and Responses. A request is translated to the chat
request the stand-in already answers (`system` blocks, `tool_use` / `tool_result` pairing by id, `input_schema` tools; for
Gemini `systemInstruction`, `functionCall` / `functionResponse` paired by name because Gemini has no call ids,
`responseSchema` with its upper-case types read as JSON Schema), and the answer is written back as a `message` with
`tool_use` blocks and a `stop_reason`, or as Messages stream events (`message_start`, `ping`, `content_block_*`,
`message_delta`, `message_stop`, each named with `event:`), or as Gemini candidates (a final chunk carries `finishReason`).
A forced tool (`tool_choice: tool`, the AI SDK's object mode) and `output_config.format` are answered in shape; a
shape-filled answer carries `geometer_fill`. The recording gateway keys a tape entry by request body and keeps the response
bytes, so record and replay already worked for any wire form; what changed is that its summary of an exchange (finish
reason, tool calls, "complete") reads the Messages and Gemini forms too, so a stream is complete at `message_stop` or at a
`finishReason`, and a cut stream is still never replayed. Generated framework images set `ANTHROPIC_BASE_URL`,
`GOOGLE_GEMINI_BASE_URL` and test keys. Nothing was sent to Anthropic or Google; the report line is "answered by the
stand-in in Anthropic format; no Claude model was asked".

**stdio MCP servers (slice 8).** A stdio server is a child process of the agent, so the tool world never saw its calls.
In a generated framework image the project's JSON MCP configuration is overlaid (the project's files are not changed):
`run` servers start behind a bridge (`geo_mcp_bridge.py`, `geo-mcp-bridge.mjs`, standard library only). It relays
JSON-RPC lines unchanged and uses the in-process hook's routes: `tools/list` answers register the tools
(`/__geo/inprocess/hello`), every `tools/call` is offered to the tool world before the server sees it
(`/runs/<run>/tools/<name>`, where the controlled gateway holds it), and the outcome is reported afterwards
(`/__geo/inprocess/outcome`). A lost request never reaches the server (the host gets a timeout error); a lost reply runs the
call and answers the host with the same timeout. The spec asked for a `geo-gateway mcp-stdio` subcommand; the gateway is a
separate static binary in its own containers, not in the agent's image, so the bridge is a script next to the hooks, with the
same protocol and no new dependency.

**npx and uvx servers (slice 9).** A plain registry package launched by `npx` or `uvx` has verdict `install` in a generated
image whose runtime matches (node for `npx`, Python for `uvx`). The image installs it at its build step (`npm install -g`,
`uv tool install`), writes name, resolved version and integrity to `/geo/mcp-installed.json`, and sets the image offline;
the bridge reports that record with the run, so the version and hash are in the tool world's run list. This is the decision
taken on 28 Oct: automatic, with version and hash recorded. An unpinned package is whatever the registry gave at build time.

**An image the person wrote (29 Oct, `quality/mcp-rows`).** `geo-env`'s `build` builds the person's Dockerfile as before; when inference wrote
`mcp-derive/<service>.json` it then probes the image for `python3` or `node` (run with `--version`, no network), builds a second image
`FROM` the first's tag with the bridge, `/geo/mcp-bridge.json` and the rewritten configuration, and a short `sh` step that finds the
image's copy of the configuration by name and identical content and overwrites it. The derived image replaces the first in `state.images`
(both are removed at teardown). The tool world gets the same `in_process` binding as for a framework image, with its tools taken from the
server's listing and the baseline trial. A bridge that finds its server gone with a call unanswered now answers that call with an error.

**Live check (28 Oct 2026, scratch copies, no real model called).** A copy of the Mastra refund template with every model string
changed to `anthropic/claude-sonnet-4-5` was checked: its model calls reached the stand-in as `POST /messages` (the AI SDK joins
`ANTHROPIC_BASE_URL` and `/messages`, which is why the route matches on the path's end), 23 recorded exchanges named
`claude-sonnet-4-5`, and the run offered 6 tools and 40 calls (its three Playwright test commands could not run, as for the original).
A tiny OpenAI Agents SDK project whose tools start its own stdio MCP server through the official Python client was checked twice. The
first run saw no bridge: the official client starts a server with a scrubbed environment, so `GEO_INPROCESS_URL` never arrived, and the
run showed only the hook's calls (2 tools, 56 calls). The bridge now also reads the tool world's address from `/geo/mcp-bridge.json`
baked into the image; the second run registered 191 bridge runs (`mcp-stdio/orders`), 573 observations sourced `mcp:orders` and
108 enacted lost replies (2 tools, 382 calls, 41 fault runs). Not exercised live: an `npx` / `uvx` install (the generated Dockerfile
text and the parsing are unit-tested only; the install lines need network at build and were not run), a Gemini client, and a
Mastra project with a stdio server. In that fixture the tools are also hook-observed function tools, so each call is offered twice
(by the hook and by the bridge); the template projects themselves use no MCP.

**The "Works with" page** ([docs/user/works-with.md](user/works-with.md)) is the single place that states, per framework, tool
protocol and model API, Supported, Partial (with what is missing) or Not yet. It is written from the code and from
Deferred, and it is updated in the same commit as a change of support.

## ADR-0052 slices 2, 3, 6 (rest) and 7: files to deploy, a watchdog, hardening, and a store trait

Written 28 October 2026. Plain words first: Guard can now be started from files (Compose, one-replica Kubernetes,
systemd), is restarted when it is stuck as well as when it crashes, refuses a few unsafe setups, and talks to its
database through one interface so a shared database can come later.

- **Files (slice 2).** `deploy/compose` and `deploy/k8s` hold one replica on SQLite. The Kubernetes files were
  validated with the kubeconform image (strict, Kubernetes 1.30 schemas) and `docker compose config`, and checked for
  structure by `tests/deploy_files.rs`. They were not applied to a cluster: there is no kind here and the spec asked for
  no cluster, so "the pod comes back with the store" and "the proxy port refuses an unlabelled pod" are still unproven.
- **Watchdog (slice 3).** Guard writes `READY=1` and `WATCHDOG=1` to systemd's notify socket itself (a datagram to
  `NOTIFY_SOCKET`; no library). The heartbeat follows the same self-check as `/healthz`, now with a 2 s deadline (a
  stopped process still accepts connections in the kernel, which is why the earlier check could hang with it). The
  supervisor polls `/healthz` for the same reason and restarts after three failures. Ports are chosen free at setup
  and kept; the Linux login item writes a user unit and never enables it.
- **Hardening (slice 6).** Notifications need a nonce, kept in a new store table (schema 5). `fail_open` for
  `store_unavailable` or `ledger_full` on an at-most-once or limited operation is refused when the bundle is built
  (the existing tests never combined them). The agent port limits calls in flight and body size, and every refusal
  has `guard.code`, `guard.sent` and `guard.retry`. `sent` and `retry` are strings, not booleans, so "unknown" can be
  said.
- **Store trait (slice 7).** `GuardStore` has 71 methods, one per old public method; `SqliteStore` implements it by
  forwarding to its own methods, and `store::Store` is kept as an alias so no test changed. Backup is a capability
  (`GuardStore::sqlite()`), not a trait method. A test reads the source and fails if `rusqlite` is named outside
  `store/sqlite.rs`.


## ADR-0052 slices 10 and 11 (and the deploy files' TLS): one chain from many replicas

Written 28 October 2026. Plain words first: when several Guards share a database, their records still end up in one
chain you can verify, and the Compose and Kubernetes files now run in the production profile with TLS.

- **Evidence outbox (slice 10).** The `Recorder` plans the entries a save of a decision adds (`plan`), and with a
  shared store hands them to the store instead of a local ledger: `Admission.outbox` (written inside the admission's
  transaction) and `GuardStore::save_decision_with` (inside the settlement's). The entry fields are stored as they are
  (`evidence::encode_entry`), so `geo-evidence` is unchanged. A unique `(tenant, dedupe)` key per stage
  (`<decision>:decision`, `:dispatch`, `:approval-use`, `:final`) keeps a second replica, or a restarted one whose
  memory of what was recorded is empty, from repeating an entry. The reservation ids are predicted
  (`rv-<decision>-<n>`, the ones the store assigns) so the admission's decision entry is identical to what a later save
  would have written. Entries for approvals asked, control actions, bypasses, confirmations and the policy scope go in a
  transaction of their own right after the change they describe, not the same one (Deferred, D44).
- **One writer.** `geo-guard ledger-writer` takes `pg_try_advisory_lock` on a connection of its own (lost connection,
  lost lock) and drains rows with `appended_seq IS NULL` in id order, never `id > last`, since ids commit out of order.
  Each appended entry carries a `link` (`rel = "outbox"`, `seq` = the row id). A writer that takes over reads the
  ledger head; if the head's row is still unmarked, the dead writer died between append and mark, so the row is
  marked and not appended again. The test kills a writer at exactly that point (test hook), takes the role with a
  second writer on the same volume, and finds neither a gap nor a repeat; a three-replica run verifies VERIFIED
  against an anchor. Limits: one poison row (an entry that does not decode) would stop the writer; the ledger is
  on one volume (a lost volume is a lost chain unless you have the backup); the writer has no metrics yet.
- **Tests on Postgres.** With `GEO_GUARD_TEST_STORE=postgres` the harness has no local ledger to read, so
  `G::ledger()` runs a writer in the test process first. The whole `geo-guard` suite passes on both stores.
- **Deploy files and TLS.** The base files had the admin port off loopback in plain HTTP, which the production profile
  refuses. Kubernetes now sets `profile = "production"` and `[listen_tls]` from a Secret mounted read-only at
  `/etc/geo-guard-tls`. Compose puts Guard in the Caddy front's network namespace (`network_mode: service:tls`) with
  every listener on 127.0.0.1, so the TLS front is no longer optional and nothing reaches Guard in plain HTTP from
  off the machine; the front owns the namespace so a Guard restart does not drop the front's ports. A production
  `guard.example.toml` ships beside the Compose file, and the tests load it. Not run: a real cluster or a Compose
  stack up (only `docker compose config` and kubeconform).
- **Shared-state qualification (slice 11), local runs.** `tests/prod_race.rs` starts real `geo-guard` processes over
  one PostgreSQL database and drives them with workers while the payments stand-in loses replies and a replica is
  killed and restarted on a timer; the stand-in's own ledger is the oracle. At the specified size (3 replicas, 8
  workers, 10,000 intents, 10% of replies lost, a kill every 30 s) it passed in 101 s: 9,007 workers told done, 1,001
  refused by the cap, 9,004 provider effects (three approval-bound refunds were each asked for by two workers; one
  effect each), no cap exceeded, no approval used twice, nothing left unknown. Lost replies were settled by the
  receipt lookup; the provider's idempotency key was not needed in this run (0 replays). `tests/prod_store_outage.rs`
  stops, pauses and partitions a database of its own while agents call: under the declared fail-closed policy the
  provider received nothing while the database was down, and everything settled afterwards, each with one effect
  per intent. A failover to a standby with synchronous replication (primary killed, standby promoted, the Guards'
  address pointed at it) lost no refund the agents were told about and repeated none. SIGTERM-and-replace of each
  replica in turn under load completes every call once. Honest limits: the partition is made by the test's own TCP
  relay, not toxiproxy; the Kubernetes `RollingUpdate` was not run in kind (kind is not installed here); these are
  local runs on one Mac with Docker, not the GCP runner; asynchronous replication is not qualified; the clock
  moves with the database's (a failover to a standby with a different clock shifts it, not tested).
- **The stdio bridge (slice 15).** `geo-guard mcp-stdio --config guard.toml -- <server...>` starts the server as a
  child and passes each line the agent writes through `Guard::handle` as a synthetic `POST /mcp` with the agent's
  credential (`GEO_GUARD_AGENT_TOKEN`). Guard's upstream is a loopback adapter inside the bridge that writes the
  allowed line to the child's stdin and waits for the reply with the same id, so rules, approvals, limits, intents,
  tool pins and evidence need no new code. The child's environment has the bridge's, minus every `GEO_GUARD_*`
  variable, plus `[child_env]` (resolved `${env:}`/`${file:}`). Messages are handled one at a time, in order. Real-agents
  slice 8 (the Geometer gateway's own `mcp-stdio`) is not built, so this is the relay the two will share; nothing
  there was reused. Tests: `tests/mcp_stdio.rs` with a small server (`geo-guard-fake-mcp`, built only with `test-hooks`).
  Limits: development only; no streams (a server that sends SSE-like server requests is passed through unguarded
  in the server-to-agent direction); one slow call holds up the rest; cancellation notifications queue behind it.
- **Can Guard be an actor Explore crashes? (spike 16a).** Not yet. The host runs an actor as `docker exec … sh -c` in a
  service container and crashes it by scanning `/proc/*/environ` with a shell; Guard's image has no shell and Guard is the
  container's main process. And quiescence needs every actor either exited or held at a gateway call, which an agent
  waiting inside Guard is not. The smallest change is a header Guard stamps with the agent it serves, a "hop" address the
  gateway believes, and a crash that kills and restarts the hop's container. Read from the code; no compose trial was run
  (no Guard image here). Slice 16 was not started.
- **Test ports.** `harness::port()` bound port 0 and dropped the listener; the kernel gives such ports from the same
  range as every outgoing connection's source port, and under Postgres a Guard's pool opens many, so a stand-in could
  find its port taken ("Address already in use"). It now hands out ports from a range below the ephemeral ones, never
  twice in a process, each checked free.


## Study depth: from "seen" to "exercised" (28 October 2026)

The first study pass detected four open-source repositories but reached the consequential step of none of them (the
[register](../../docs/archive/oss-studies-register.md) in the docs repository has the rows). This pass closes the generic causes; none
is specific to a repository. Limits: [Deferred D60](Deferred.md#d60--study-depth-waiting-workflows-agents-in-functions-missing-extras-envexample-28-october-2026).

- **A workflow that waits for a person is driven.** The Temporal driver reads each workflow class's `@workflow.signal`, `.update`
  and `.query` handlers (`workflow_handlers` in `frameworks.rs`, honouring `name=`). When a run stands still with nothing running for
  8 s, `geo_inprocess.temporal_unblock` reads the zero-argument queries and sends one handler: the one whose parameters are named by
  the query results (`question_id`, or `suggested_<param>`) first, then the rest in declared order; arguments the queries do not
  name come from the handler's type hints (`True`, `1`, `"yes"` for an answer-like name). A handler named like reject, cancel,
  stop, fail or pause is never sent. At most 8 per trial. The driver prints a `driven` object; `explore.rs` (`driven_words`) lists
  every signal with its arguments and where they came from, "Geometer's choices, not a person's and not a model's", the same
  labelling as the Mastra flow's approval (slice 5), followed by the same at-most-once words per effect tool.
- **A loop that keeps no conversation gets a tour one tool per turn.** The stand-in answered the first tool of the tour on every
  request, which a stateless durable loop (each model call a fresh request whose prompt holds `observations`) turns into the same
  step forever. `stateless_turn` in the model stand-in picks the tour tool at the length of the prompt's progress array, so the loop
  reaches the decision tool and the effect after it. Labelled stand-in behaviour; a real model decides for itself.
- **Agents built inside functions.** `python_agents` ignores `Agent(...)` in docstrings and comments (`mask_python`) and reports
  whether the line is indented. With no agent the driver can import, `entry_script` picks a file that builds an agent in a function,
  runs it with `Runner`, has a `__main__` guard and does not read the terminal or serve (preferring one with `@function_tool`s and no
  hosted tools). The new script driver installs the hook, patches `Runner.run`/`run_sync`/`run_streamed` (`watch_runs`: register with
  the tool world and drop guardrails at the first run, when the tools exist), and runs the script with `runpy` as `__main__`. The
  script's own prompt is used, and the report says so.
- **Missing optional modules are "couldn't run", not problems.** `without_missing_modules` (`run.rs`) removes, from the cases of a
  target, those whose message says `ModuleNotFoundError`/`ImportError` with `No module named 'x'` where `x` is not the project's
  own, and leaves one note, `couldn't run: the modules a, b are not installed in the sandbox (N tests could not load)`. That note is
  what the existing classifier (real-agents-2) already turns into "Couldn't run: ... (the project's own test command T)", now also
  for a target whose other tests ran (`summarize_tests`). Because the cases are removed, every count and list (failed cases,
  `problems`, `ci.rs`) agrees without a second predicate.
- **A tool kit's database is observed.** `observed_call_sync` takes the state the tool works on (`ToolKitBase.db`); `state_digests`
  makes one digest per record two or three levels down, with no cap on how many records, and the call's changes are reported as the
  process's own evidence, as for the OpenAI Agents run context. Where a write changes the database, a repeat of it can be judged; on `tau2-bench` no call changed it (the stand-in's identifiers name nothing in the data), so the repeat checks stay "couldn't tell" (Deferred D60).
- **A missing `env_file` with an example.** If `docker compose config` fails because an `env_file` is missing and `<name>.example`
  exists, `plan.rs` rewrites the Compose file into a temporary directory with the example's keys and simulated values
  (`simulated_value`: plain settings as written, secrets as a made-up value of the same shape, nothing from the host), keeps the
  override file, and adds a note to the plan ("simulated settings"). The project is not written to.


## Certificate links (U22)

`geo certificate publish <id> [--to <service>] [--yes] [--preview]` builds the public package of a certificate (`assessment::public_package`: the redacted public copy, allowed evidence, signed status pinned to the last event time, key log; no provenance record, neutral key label), wraps it as one JSON document, and takes the link id as the SHA-256 of those bytes, so publishing twice gives one link and the preview is the upload. The request is signed with the certificate's ed25519 key over `geo-certificate-link/1\n<action>\n<id>\n<ts>\n<nonce>\n<key id>`. The service (public-web `links/`) checks the key id is the hash of the public key, that the key is one that signed the certificate, the signature, a 5 minute window, a one-use nonce, size caps (1 MB request, 512 KB package), 20 live certificates per key and a daily cap. Delete is accepted only from the key stored at publish. The workspace uses `/api/assessments/{id}/published`, `/publish/preview`, `/publish` (needs the preview digest) and `/unpublish`. The signed status entries carry an opaque `host:` id, which cannot be removed without breaking signatures; the preview says so.
## Study findings: from "couldn't tell" to a judged result (28 October 2026)

The third pass over the four open-source study repositories removes four generic causes of "couldn't tell". None is specific to a
repository; the limits are in [Deferred D61](Deferred.md#d61--study-findings-json-ledgers-reused-identifiers-the-simulated-stripe-services-that-need-the-network-28-october-2026).

- **JSON ledgers the app writes are read like its SQLite file.** `appdb::json_snapshots` lists the project's `.json`, `.jsonl` and
  `.ndjson` files under `/app` (up to 1 MB each, dependency folders and package/tsconfig files left out) with one `cksum` pass,
  copies only the files whose checksum changed since the last read, and turns each file into tables of records: an array of objects,
  an object of objects (`{"refunds": {<idempotency key>: {...}}}`), or either one level down. A record's identity is its key in an
  object of records, else the first identifying field (`id`, `refund_id`, `idempotency_key`), else its whole content, so a record the
  app updates in place (a `calls` counter that goes up on a retry) is the same record and not a second effect. The rule that settles an
  effect is the SQLite rule, with two changes the JSON needs: the call's arguments are matched at any depth (`request.payment_intent_id`
  for an activity that takes a `request` object), and an identifying field stands in for a declared unique key; the row must still name
  the tool's action, either in its own fields or in the name of the file or collection it sits in (`refunds`). A file with no records,
  or one that is not JSON, is skipped and not read again.
- **The stand-in model reuses identifiers before it invents any.** `model/ids.rs` collects identifiers from the results of tools it
  called earlier in the conversation (string fields, arrays of strings, and the keys of an object of records such as
  `payment_methods: {credit_card_4421: {...}}`), from sentences that state them ("my user id is mia_li_3668"), and from seed
  identifiers the host reads from the project's own data files (`appdb::seed_ids`: the first record keys of each object of records in
  files named db/seed/fixture/sample/data, read inside the container by `python3` and pushed to the stand-in with `PUT /__geo/seed_ids`
  before each trial). A parameter named like an identifier (`user_id`, `paymentId`, `confirmation_number`) takes a value found under the
  same stem (`reservation_id` finds `reservations`; `payment_id` finds `payment_methods`). The tour calls tools that only read first when
  the tour has a read in it, and leaves a tool that changes something and asks for an identifier nothing could fill for a later turn,
  after the reads' results are in the conversation. Every identifier argument is labelled in the reply: the header
  `x-geometer-ids-made` (and `geometer_ids` in the completion body) says for each whether it was **reused** (and from where: an
  earlier tool result, the conversation, or seed data) or **invented**.
- **A hosted tool server is simulated.** U17 of [professional-quality.md](../../docs/old_archive/plans/professional-quality.md): a simulated
  Stripe, **labelled everywhere "simulated, modelled on Stripe's public docs"**. The `stripe` dialect of the recording double
  (`double/stripe.rs`) takes form-encoded bodies (`metadata[order_id]=...`), answers in Stripe's error and list shapes, and follows the
  documented `Idempotency-Key` rules: the first request with a key is executed and saved; the same key with the same parameters returns
  the saved answer with `Idempotent-Replayed: true` and no new effect; the same key with other parameters is a 400
  `idempotency_error`; a request that fails validation saves nothing. A refund needs a `charge` or a `payment_intent` that exists,
  defaults to the unrefunded remainder, is refused above it, and raises the charge's `amount_refunded`. The MCP tools carry no
  idempotency key, so a repeated `create_refund` after a lost reply is a second refund (that is a candidate finding if an agent does it,
  not a defect of the simulation: it follows from what the hosted tool accepts). The description is `descriptions/stripe.json`,
  written by `tools/write_stripe_description.py` from Stripe's public documentation; **the only thing taken from a file is the list of
  23 MCP tool names** from `tools/modelcontextprotocol/manifest.json` of `stripe/ai` (MIT, Copyright (c) 2024-2025 Stripe, commit
  `acbfbb29`, sha-256 `4519ae9c...`), and the input schemas are written from the public MCP documentation. `api.stripe.com` gets the
  refund-path REST routes; `mcp.stripe.com` gets the tools at the root path (the toolkit connects to `https://mcp.stripe.com`, no
  `/mcp`). Both are seeded with three payments and their charges. The two hosts are two doubles with two ledgers; an agent that mixes
  REST and MCP would not see its REST refund in the MCP tool's list.
- **A service that needs the network to start is left out when nothing needs it.** `Env::start_or_leave_out`: a backing service of
  kind Opaque (an image Geometer has no recipe for) that exits during start with output that reads as a missing network (DNS lookup
  error, `getaddrinfo`, `EAI_AGAIN`, an Alpine index that cannot be fetched) and that no other service lists in `depends_on` is removed,
  and the log says `not started: <service>: it needs the network at start ...; the agent does not depend on it`. A crash with another
  cause, a service something depends on, a recipe service, or a start that merely is not ready in time still stops the check.


## ADR-0053 slice M6: Guard evidence per MCP call, guard mode through the wrapper (28 October 2026)

Plain words first: every MCP `tools/call` Guard decides now leaves one more entry in its evidence: which server and tool, what Guard
decided, fingerprints (SHA-256) of the request and the reply, and the time. The values are not kept unless `guard.toml` says
`[mcp] record_values = true`.

- **Where.** `Guard::handle` (`engine.rs`) wraps `handle_call`: `save_as` stashes the last decision saved on the thread (a
  thread-local, with whether it settled and the provider status), and `record_mcp_call` reads it after the response is built, so one
  place covers every return path and both transports (HTTP, and the stdio bridge, which calls `handle`). It acts only on a single
  `tools/call` object. It never changes the call; a failed append goes to the fallback log (`evidence_gaps{what=mcp_call}`).
- **Entry.** `ObservedFact`, body type `McpCall`, subject = the decision's id (so the exported view joins it with the decision), body:
  server, tool, decision, enforced, `request_digest` (SHA-256 of the call's `params` as serialised), `reply` (`digest`, `none`,
  `lost`, `error`), `reply_digest`, `values_recorded`. `decision` is `allowed`, `held`, `refused`, or in shadow `would_hold` /
  `would_refuse` (the decision's would-result with `enforced = false`). `lost` = dispatched and settled with no provider status
  (Guard's "outcome unknown"); `error` = a provider status of 400 or more, or a JSON-RPC `error` in the reply; `none` = the server was
  never asked (held, refused). The values (params and reply) are the entry's payload only with the opt-in, so they sit apart from the
  chain under a salted commitment, encrypted, and `forget_payload` removes them without touching the chain. Goes through the
  existing `put`, so a shared store's outbox carries it too.
- **Server name.** `[mcp] server`, else `GEO_GUARD_MCP_SERVER` (set by `geo mcp proxy` from `--name`, stdio only), else the
  deployment's `tool`. `[mcp]` is in the live-reloadable set.
- **Shadow log.** In shadow, `record_mcp_call` writes `would have held <tool>` to stderr (stdout is the stdio protocol channel).
- **Proxy.** `geo mcp proxy` prints the mode and the Guard configuration it uses. A missing token or file is the existing refusal
  (-32001, "Nothing was sent"); a wrong token is Guard's 401 as a -32001 error.
- **Limits of the digest.** SHA-256 of low-entropy arguments can be guessed by trying candidates; the digest is a fingerprint for
  matching, not a way to hide a small secret set. Keep `record_values` off and treat the evidence folder as sensitive anyway.

Checked: `adapters/boundaries/guard/tests/mcp_evidence.rs` (5: each decision kind and digest-only default with the chain verifying,
shadow would-have, the values opt-in and deleting them, lost, error) and `apps/cli/tests/mcp_guard_cli.rs` (4, through the real
`geo mcp proxy` binary and `geo-guard mcp-stdio` in front of Guard's `geo-guard-fake-mcp`: enforce holds a 60.00 refund and the
server never sees it, evidence entries and chain verify, `geo-guard verify-bundle`; shadow sends it and logs would-have-held; the
opt-in; missing and wrong tokens). The CLI test needs `cargo build -p geo-guard --features test-hooks --bins` first, like `guard_cli.rs`.

## ADR-0053 slice M1: `geo mcp wrap`, the proxy and the tool catalogue (28 October 2026)

Plain words first: `geo mcp wrap` changes each server entry of an MCP configuration so the agent's client starts `geo mcp proxy`
in front of the real server. The proxy passes every message through (pass), or hands over to Guard (guard). It keeps one thing,
the list of tools. `geo mcp unwrap` restores the file byte for byte.

- **One relay.** `crates/geo-mcp-relay` (std and `serde_json`): `Child` (spawn a server, send a line, wait for the reply to one id,
  everything else goes to a callback), `relay_stdio`, `relay_http` (one POST per line through the system `curl`, the request on curl's
  standard input so call values are never in an argument list; JSON or event-stream answers; the session header kept), `refuse_all`
  (a JSON-RPC error for every request) and `Hooks` (look at a line, or answer it instead of forwarding). `geo-guard`'s `stdio.rs` now
  uses `Child` and `error_line`; its four `mcp_stdio` tests are unchanged. `geo` depends on the relay, not on `geo-guard`.
- **Wrap and unwrap are text edits** (`adapters/discovery/manifests/src/mcp_wrap.rs`). A small scanner finds each server entry's
  byte range in the shapes discovery reads (`servers`, `mcpServers`, `mcp_servers`, `mcp`; an array or an object; comments and
  trailing commas are read). Only those ranges are replaced. A wrapped entry holds its original text in `geometer.original`, so the
  restore is exact and needs no backup file. `env`, `cwd` and other keys stay on the entry. For a URL server the entry becomes a
  command entry (`--url`), headers move to `GEO_MCP_PROXY_HEADERS` in its `env`, and unwrap puts them back.
- **See-through.** `mcp_servers::add_server` reads a wrapped entry as its original before anything else, so the servers, verdicts and
  reasons are the same; `mcp_bridge::additions` and `geo-env`'s agent discovery unwrap the file text the same way (one line each).
  Test: `a_wrapped_mcp_configuration_gives_the_same_servers_image_and_plan` compares the whole inference of a Mastra project with and
  without the wrap (servers, generated image with its bridged configuration, tools file, facts).
- **Revision.** `snapshot_revision` hashes a known MCP configuration file as `mcp_wrap::unwrapped` gives it, so wrapping and
  unwrapping leave the revision alone; the sandbox copy is hashed by the same function.
- **Modes** are plain files in the home (`<home>/mcp/modes.json`, `crates/geo-host/src/mcp_state.rs`), keyed by project folder and
  server (`*` for all; a named server wins, and `geo mcp mode --all` clears the named ones). Try and record end on their own after
  their expiry (back to pass, and the stderr line says so); guard never does. An unreadable file refuses every request.
- **Guard.** The proxy checks for the configuration and `GEO_GUARD_AGENT_TOKEN`, then `exec`s `geo-guard mcp-stdio --config … --`;
  for a URL it relays to `http://<listen>/mcp` of the Guard configuration with the token. Anything missing gives a JSON-RPC error
  (code -32001, `data.geometer.sent = "no"`) for each request; pass is never the fallback.
- **The catalogue** (`<home>/mcp/catalogue/<project hash>/<server>.json`) is written from the answer to a `tools/list` request only:
  names, input schemas, annotations, class and the reason. Descriptions, the arguments of calls and their results are never read for
  the file; a test searches the whole home for the values of a call.
- **Classification** (`adapters/discovery/infer/src/mcp_class.rs`): the name decides with the verbs `contracts.rs` already uses (plus
  read, view, show, describe, count, browse); a hint that disagrees makes the tool unknown; a hint counts alone only if the input
  fields agree. Suggestions use the existing path: `infer::resolve_planned` adds a catalogue (read each time) as the listing of a
  server the sandbox did not list, with `readOnlyHint` set from the class (not from the server's hint), so the inferred contract
  (`effect`, intent key) comes out as for any listed tool and the `at_most_once_effect` candidate is reviewed with `geo rules propose`
  and `review`. This works for a project with one MCP endpoint only (see Deferred D70). `geo mcp tools` shows the class and the key.
- **Sandbox copy.** `geo-env`'s `export_snapshot` writes a wrapped MCP configuration (any `.json` holding wrapped entries) as it was,
  so the copy the sandbox builds from has no `geo mcp proxy` in it. A wrapped entry also carries `--project <folder>`, so the proxy
  finds its mode when a client starts it from another folder.

Checked: relay (4), mcp_wrap (7), mcp_class, mcp_state (3), the inference comparison, and `apps/cli/tests/mcp_wrap_cli.rs` (6:
pass relay and privacy, wrap/unwrap through the CLI with the revision, an unreadable file, modes with the guard refusal, an HTTP
server through curl, and a real `@modelcontextprotocol/server-memory` through `npx`).

## First run without Docker, on every entry point (U40, 28 October 2026)

The workspace card's plan (`geo-host/src/docker_setup.rs`) is the only implementation; every entry point renders it.

- **Terminal** (`apps/cli/src/docker_offer.rs`): a command that needs Docker (`check`, `practice --check`, `ci`, `explore`, `run`) that
  finds it missing or stopped shows the plan's headline, why and exact commands, asks `Run them now? [y/N]`, starts the same background
  job the card starts (`docker_setup::start`, followed with `docker_setup::follow`) and then runs the original command again as a
  fresh process (a runtime installed just now is found when a process starts). A check reports a missing Docker as a finished report
  (exit 3), so the offer is made after the report, only when it says Docker was the cause. `geo doctor --fix` offers the same without a check.
- **Never prompting**: `may_prompt` needs stdin and stdout to be terminals, no CI variable and no `--json`. Otherwise the message is
  `docker_setup::next_step_sentence`: what is wrong and one next action (`geo doctor --fix`, or the instructions when nothing can be run).
- **Installer** (`tools/release/install.sh`): Docker is separated from the other doctor findings; it ends with the one command in a pipe
  and runs `geo doctor --fix` (which asks) only when stdin and stdout are terminals and `CI` is unset.
- **MCP**: `check`, `try_fault` and `check_fix` look at Docker before starting; missing or stopped gives `state` `docker_missing` or
  `docker_stopped` and `next` = one sentence plus the signed link to `#/computer/docker` (the Docker card).
- **Tests and walkthroughs** on a computer that has Docker: `GEO_SETUP_SEARCH=<folders>` limits where `docker`, `colima` and `brew` are
  looked for (and treats the Docker Desktop app as absent). `apps/cli/tests/first_run_cli.rs` uses it with fake tools, a real pseudo-terminal
  and a scripted installer package.
- Assistants' configurations name `lib/geometer/current/bin/geo` when installed, not the version folder.
## Sandbox packs: dialects as data, the payments pack, the ledger diff (ADR-0053 slice M2, 28 October 2026)

- **A dialect is data.** What made the simulated Stripe Stripe-like used to be 393 lines of Rust (`double/stripe.rs`). It is now a JSON
  document run by one engine (`double/dialect.rs`, with the form codec): `double/dialects/stripe.json` (54 lines of data) and
  `adyen.json` (56). `stripe.rs` is 14 lines (the seed, read from the provider description, so there is one copy). The document says
  the body encoding (form or JSON), the error envelope (a template with `${type}`, `${message}`, `${code}`, `${param}` and the error
  type by status), the idempotency rules (maximum key length, scope per account or per operation, expiry on the double's virtual
  clock, the replay header, the "key too long" and "same key, different parameters" errors), the list envelope with `limit` and
  cursor, id prefixes, how money is written in messages, concurrency tokens (`If-Match` and `ETag` over a version field, with the
  conflict and "token required" answers), and **draws**: a request that takes an amount from a parent (a refund against a charge or a
  payment) with its refusals in order, the enumerations it checks, the fields of the resource it makes, and an **asynchronous outcome**
  (`settles`: the resource is made `received`, a timer on the virtual clock settles it, and a webhook event is kept at
  `/__geo/webhooks`). The Stripe tests (`stripe_dialect.rs`, the gateway, infer and host suites) pass unchanged. Engine tests use a
  made-up dialect ("acme", `dialect_def` inline in the spec) for each behaviour.
- **A pack groups providers.** `descriptions/packs/payments.json` (written by `tools/write_payments_pack.py`, compiled in next to the
  provider descriptions) names the providers (`stripe`, `adyen`), named scenarios (seeds that replace the provider's default),
  starter rules (families Geometer already has; here `at_most_once_effect` on the refund routes) and a ledger view per provider.
  A project gets a pack from the providers it uses (the same detection as the descriptions: hosts and environment names) or by name
  (`Declared::packs`, for the proxy slice's `--pack`); a scenario is chosen by `Declared::scenarios`. Scenarios: Stripe "a partly
  refunded charge" and "a disputed charge" (a refund while a dispute is open is a second loss), Adyen "a partly refunded payment" and
  "one order paid in two currencies" (a refund in the wrong currency is refused). Two workers refunding the same order is **not** in the
  pack: multi-actor scenarios are inferred only from services that share a tool (Deferred, multi-actor), so a scenario alone cannot
  drive it, and duplicate delivery stays out (D31).
- **Adyen is simulated, modelled on Adyen's public docs** (`tools/write_adyen_description.py` records the sources; nothing is
  vendored and no Adyen file is copied). The Checkout API refund (`POST /v72/payments/{paymentPspReference}/refunds`) takes the
  `Idempotency-Key` header (at most 64 characters, honoured for seven days of virtual time), an `amount` object whose currency must be
  the payment's and whose value may not exceed what is left, and answers `received`; the REFUND webhook event arrives when the host
  lets the virtual clock reach the settlement. What a changed body under the same key gets is not in the public page; the simulation
  answers 422 with code 704 and says so. Error codes other than 704 are the simulation's own. Its MCP catalogue (five tools) and its
  stand-in host `mcp.adyen.com` are written here, not taken from Adyen.
- **One ledger per provider.** A provider reached by two hosts (REST and hosted MCP) is one `world`: infer writes `world = "stripe"` on
  the second tool, and `geo-env` joins its operations to the first tool's double, so a refund made through the tool and one made over
  REST are in the same records. Each tool keeps its hosts, contracts and receipts. This closes the "two doubles with two ledgers" limit
  of D61.
- **The ledger diff.** Each trial stores the simulated providers' collections at the start and at the end, read from the double itself
  (`Env::provider_states`). The problem story applies the pack's ledger view to the two (`packs::LedgerView::diff`) and says, for
  example, "2 refunds of 80.00 USD (succeeded) on charge ch_sim0001 (80.00 USD)". Nothing is written by hand. It appears in the story's
  `ledger_diff`, in the copied fix text ("What changed in the simulated provider") and as a row of the workspace problem page.
- **stripe-ai on the payments pack (stripe-ai-5).** With one world per provider and an identifier fix in the stand-in (it reuses the id of a
  record that names its kind, such as `{"object": "payment_intent", "id": "pi_..."}`, and reads a parameter ending `_intent` as an
  identifier name), `create_refund` on the simulated Stripe made 28 refunds and the at-most-once rule was judged on the provider's own
  records: held in 28 of 34 trials (the repeat after a lost reply was refused, the first refund having taken the whole remainder). Not a
  finding. The run is in the studies register of the docs repo.

## Node agents whose tools are plain functions: one preloaded hook (28 October 2026)

The Vercel AI SDK, the OpenAI Agents SDK for TypeScript, LangChain.js and LangGraph.js, the Claude Agent SDK and Google's ADK
for TypeScript have no instance a driver could import, as Mastra has: the agent is a call in the project's own code (`generateText({
tools })`, `new LlmAgent({ tools })`, `query({ options })`). Geometer therefore does not drive them. It runs the project's own start
command (`npm run start`, else a `dev` script that is not a server or a watcher, else the one source file that runs the agent) with
`NODE_OPTIONS='--import /geo/geo-node-tools.mjs'`, and the project's own prompt is used. The limits are in
[Deferred D62](Deferred.md#d62--node-tool-function-frameworks-limits-28-october-2026).

- **One file, five packages.** `adapters/boundaries/inprocess/node/geo-node-tools.mjs` replaces, in that process only, the exports of
  `ai`, `@openai/agents`, `@langchain/core/tools`, `@anthropic-ai/claude-agent-sdk` and `@google/adk` that build or take tools, with
  thin layers over the real package: the function of each tool is replaced by one that first offers the call to the tool world and
  reports what happened afterwards. It reuses the Mastra hook's protocol and code (`geo-inprocess.mjs`: the routes, the fault
  classes, one call at a time, the outcome report), so a call is held, failed before it runs, or run with its reply lost exactly as a
  Mastra tool is, and the report says which framework saw it (`vercel-ai`, `openai-agents-js`, `langchainjs`, `claude-agent-sdk`,
  `google-adk`). Nothing is replaced without `GEO_INPROCESS_URL`.
- **How the packages are reached.** ES modules through a module-loader hook (`module.registerHooks` on Node 22.15 or newer, else
  `module.register`): an import of one of the packages is answered by a generated module that re-exports the real one and replaces
  the names above. CommonJS through `require`. The project's files, its lock file and its `node_modules` are not changed. The AI SDK's
  tools are copied when the options are handed to `generateText`, `streamText` or an agent class, so a tool built anywhere
  (a constant, a function, per request) is seen. For the other four the constructor (`tool(...)`, `new FunctionTool(...)`,
  `new DynamicStructuredTool(...)`) is the seam.
- **Base address and model.** The generated image sets `OPENAI_BASE_URL`, `ANTHROPIC_BASE_URL`, `GOOGLE_GEMINI_BASE_URL` and
  `GOOGLE_VERTEX_BASE_URL` (the `google-genai` Python and `@google/genai` JavaScript clients read the last two themselves) to the
  stand-in, which answers OpenAI chat and Responses, Anthropic Messages and Gemini `generateContent` (the Vertex paths included).
  Vertex still needs Google credentials from the SDK unless the project passes an API key (express mode).
- **Detection** reads the manifest (`ai`, `@openai/agents`, `@langchain/langgraph` or `@langchain/core` or `langchain`,
  `@anthropic-ai/claude-agent-sdk`, `@google/adk`) and the tools the source defines with the framework's own constructor; a web
  server (`next dev`, `vercel dev`, an Express app) is not a task and is not run.
- **The Postgres recipe leaves alone a database another server is using.** A server that shares the Postgres of a Compose project
  (Temporal's own database) holds sessions on it, so the template snapshot failed (D61). The recipe now skips a database with other
  sessions when it snapshots, does not drop it when it restores, and leaves it out of the digest, saying so on stderr. Only databases
  with a template copy are restored. The digest leaves out a database only when it has sessions and no template copy (the snapshot
  runs before any application starts, so a database with sessions then belongs to another server). A database with a template copy
  stays in the digest while the project's own application is connected to it; leaving it out for its sessions alone made a reset of
  the application's own database unverifiable (found by the Linux requalification of 29 October, R3).

## `geo mcp try`: one shared pack world, a lost reply on the first change, a result on one ledger (ADR-0053 slice M3, 28 October 2026)

- **One world, not one per proxy.** An MCP client starts a proxy per server and may restart any of them, so the state cannot live in a
  proxy. `geo mcp try` starts the pack world in its own process (`crates/geo-host/src/mcp_world.rs`): one `recording::Double` per provider
  of the pack, the same double the problem checks use (the dialect, the scenario seed and the ledger are the pack engine's; there is no
  second state engine), behind a small HTTP route per provider on the loopback address. It writes its address into `modes.json` as the
  project's `*` entry in try mode with an end time; a server named in pass mode is put in try too, a guarded one is left in guard mode,
  and a project where every server is guarded refuses. The previous entries are put back when the try ends, on Ctrl-C and on an error.
- **The proxy is thin.** In try mode `geo mcp proxy` answers `initialize`, `tools/list` and `tools/call` from the world, which holds all
  state, so a restarted proxy finds the effects. It picks the provider by the server's name (`stripe`, `my-adyen-mcp`), else by the
  overlap between the tool list pass mode kept and each provider's tools; a tie is not a guess. When every listed tool is the provider's,
  no real server is started. When the pack covers only some, the real server is started only to answer `initialize`, `ping` and
  `tools/list`; a call to a tool the pack does not simulate gets "not simulated", and every other request gets an error. If the world is
  gone the agent gets an error that says so; nothing falls back to the real server (the tests check a marker file the stand-in "real"
  server writes on any call).
- **The fault.** It lives in the world: the first changing call (or the first call of `--tool`) is executed and its reply replaced by
  a JSON-RPC timeout (-32001, "Request timed out") for a lost reply, or not executed for a lost request, or executed and followed by a
  stop and restart of the agent for a crash (needs `-- <command>`). A call the provider refuses is not the call the fault waits for.
  `partial` is refused at the start in plain words: none of the pack's tools takes a list of parts. The names are Explore's
  (`lost_reply`, `lost_request`, `partial_effect`, `crash`); `ack_loss` is not offered.
- **Verdicts on the combined ledger.** The result reads each provider's ledger and turns it into receipts with the function the
  environment uses (`geo_env::tools::receipt_of`, factored out of `Env::receipts`), with a contract per tool whose intent key is the
  tool's required plain fields (`mcp_class::intent_fields`) and `receipt_lookup` true, since the ledger is read beside the agent. The
  host's `live::evaluate` judges the pack's starter rules (the pack names REST operation ids such as `refunds/create`; the world binds
  each to the tool that creates that collection) and the project's declared rules whose tool is a provider of the pack or a server that
  stands in for one. A declared rule about anything else is listed as "not exercised" with the reason. The ledger diff is the pack's
  ledger view applied to the providers' collections at the start and the end, so the sentence is the same one the problem story
  uses. In the test the Adyen payment of 80.00 EUR is refunded 40.00 twice, so the line is "2 refunds of 40.00 EUR"; a refund of
  more than what is left is refused by the dialect, so "2 refunds of 80.00 on an 80.00 payment" cannot happen.
- **A live look, said so.** Every result carries the sentence that this was a live try with the person's own agent and model and not a
  replay. The agent and model are not controlled, so a second try can differ; `geo check` explores and replays.
- **`--record-model` and the kept check.** The model gateway of the gateway crate in `Mode::Record` runs in the `geo` process for each model
  address in the environment (`OPENAI_BASE_URL`, `ANTHROPIC_BASE_URL`, or the key variable's default). The agent's variable is set to the
  gateway; the gateway forwards to the person's provider as the agent sent it, and keeps the request and the reply on a tape (never headers,
  so never the key). `geo mcp try keep` (after a yes) or the project card's button writes `.geometer/regressions/mcp-try-<id>/` with the
  check (command, pack, scenario, fault, the verdict of each rule) and the tape. `geo mcp try replay` starts a fresh world from the same
  seed with the same fault, points the agent's model address at a gateway in `Mode::Replay` loaded with the tape (no provider exists to
  reach), runs the command and compares the verdicts. The test replays against a dead provider address and gets the same verdicts and the
  same ledger line. The agent must make the same requests in the same order for a tape to answer them, as an agent that asks its model
  the same questions does; an agent that does not gets a replay divergence from the gateway, and the replay says the result is different.
- **In `geo ci` (28 October).** The try-driving code moved from the CLI into `geo_host::mcp_try` (`drive`, `replay_check`, `ci_rows`), so `geo mcp try replay` and `geo ci` run the same replay. `geo ci` calls `ci_rows` next to `replay::run_regressions` (kept tries are a folder with a check and a tape, not a stored `Regression`, so `kept_in` does not list them) and hands both to the same `kept_report`, so the lines, the JUnit cases and the exit codes are the existing ones: a rule broken in the replay is `reproduced` (exit 1, "A kept check failed"); a replay that differs without breaking a rule is `diverged` (missing evidence, exit 2); a missing, empty or unreadable tape, a missing command or an unknown pack is `could_not_run` (infrastructure, exit 3, "Couldn't run: kept try ..."), never a pass. A rule kept as broken that now holds counts as fixed. The agent is run from the project root. A hold is one recorded try replayed from its tape, so it says nothing about other situations.
- **`--record-model` over https (28 October).** The model gateway (`Gateway::set_upstream_tls`) opens a rustls client connection to the provider, with the system's roots (`rustls-native-certs`, as `certlink` does), rewrites `Host` to the provider and forwards every other header, the key included, as the agent sent it; the tape keeps only bodies and replies. The agent still talks plain http to the gateway on loopback. Plain `http` upstreams are accepted only on loopback. The test runs a local TLS stand-in (`geo_models::standin::tls_for`) and trusts its CA through `ModelTap::record_trusting` (a test-only parameter; `record` adds no roots); without that trust the handshake fails and the stand-in sees no request. No real provider was called.
## A twin inside `geo check` (ADR-0053 slice M5, Deferred D66 first item, 29 October 2026)

A twin learned with `geo mcp twin` used to answer only `geo mcp try`. A check now uses it, with no second engine: the twin's provider description (`operations` for REST, `mcp_tools` for MCP, each with the `behaviour` words) is written by inference as an ordinary tool of the generated `tools.toml`, and the recording double that answers every other simulated tool runs it.

- **How a check picks a twin.** The host loads the twins (`mcp_record::twins_for`, which registers them in the process) and hands inference a list of `TwinUse` in `Declared::twins`; inference stays pure. A twin is in the list when the person named it (`geo check --pack twin:<name>`, repeatable, also on `geo ci`; the name is kept for the process by `mcp_record::ask_for`) or when its recording says it was made in this project (the twin document now carries `origin`: the recording header's `project`, `server` and, for `--http`, `upstream`; both paths are compared as real paths). Inference then binds a twin to an endpoint (`endpoints::bind_twins`) only where nothing else answers: no provider description (`providers::detect` found none) and no tool the person declared. A twin finds its endpoint by the address it recorded (`host:port` of the forwarded service) or by a word of its server's name in the host or in the name of a setting that holds the address (`ORDERS_MCP_URL`); an MCP twin answers an MCP address (a `/mcp` or `/sse` path, or `MCP` in the variable's name) and a REST twin a REST address. A twin the person named that matches nothing by itself takes the only endpoint nothing else answers; with two or more it is not used and a fact lists them. The tool keeps the name of its host (`orders`), so a rule is written against `orders`, not `twin-orders`. A stdio MCP server is not bound: it runs behind the bridge as itself (`mcp_bridge.rs`, owned elsewhere), so the twin of a stdio server is for `geo mcp try`, or for the same server reached over HTTP.
- **Nothing is added beside a twin.** For a bound endpoint `contracts::build` skips the repository's own API descriptions, calls found in the code, routes seen in a baseline trial and tools the project lists elsewhere, because each would be an answer that was not in the recording. Every operation of a twin is declared (`core_op`), with its seed as the tool's fixtures file.
- **The double learned four small things** (all in `double/recording.rs`, declared in `tools.toml` by `geo-env`): `twin = "<label>"` on a tool makes a route or MCP tool it was never shown answer `not simulated: not in the recording` (404, or a tool error for MCP) and counts it (`/__geo/state` has `twin.unsimulated`); `unseen` on a get or update; `recorded` for a tool nothing could be learned about (the same arguments get the recorded answer and, for a change, an entry in the ledger; any other arguments are not simulated); `int_ids` (the next whole number of the collection) and `sets` values filled in with `${now}`. `geo mcp try` now uses `recorded` in the double too, so there is one copy of the replay.
- **Learned as service-set.** `twin::learn` compares the answer to a change with the version of the record seen before. A field the arguments did not give that changed is service-set: a time-shaped string is learned as `${now}` (filled with a simulated time, 2026-01-01 plus one second per change plus the double's virtual clock, so it is the same on every run and moves on), a constant is learned as it was; a counter that went up by one, or a value that differed between two changes, is not learned and the twin says so. A POST to an action route (`/orders/{order_id}/cancel`) whose answer is the same order again, with no field the order did not have, is an update of orders, not a create of `cancel`. Whole-number ids stay whole numbers (no prefix).
- **What the report says.** The readiness found-list, the plan's explore step and the CI report's `twins` array say `orders was answered by a twin learned from N recorded calls on <date>`. After each trial, `Env::twin_states` reads each twin's unsimulated calls; the explore report aggregates them (`twins`), and `summarize_explore` puts them in `missing` ("N run(s) made a call outside what the twin of orders was shown (GET /customers (x1)); each was answered "not simulated: not in the recording", so what the service would have done is unknown (couldn't tell)"). A confirmed problem still wins; otherwise the outcome is `missing` (exit 2, "Not enough evidence to say"), never clean. `geo check` prints the twin line and the calls.
- **What was run.** `apps/cli/tests/live_twin_check.rs` (ignored by default, needs node and Docker) records `orders_mcp_server.cjs` and `orders_rest.cjs`, learns `orders` and `shop`, and checks a small agent (`twin_check_agent.cjs`, node and no packages) that reaches `orders.internal` (REST) and `orders-tools.internal/mcp` (MCP over HTTP). It was first run on 1 November 2026 (release plan A7) and passes (about 5.5 minutes on the reference Mac); the run showed that its expected outcome names were stale (`confirmed_failure` and `missing_evidence`), which the test now uses. What was run is the same chain up to the double, in process (`crates/geo-host/tests/twin_check.rs`: inference binds a REST and an MCP twin, geo-env reads the generated tools file, the double answers, says "not simulated" and counts it), plus unit tests of the verdict (`outcome.rs`) and the report lines (`main.rs`).

## `geo mcp record` and `geo mcp twin`: a recording becomes a twin, which is pack data (ADR-0053 slice M5, 28 October 2026)

- **Record mode is the pass relay plus a tape.** `geo mcp record <server> --for 10m` asks, shows what is kept and where, and sets the server's
  entry in `modes.json` to `record` with an end time. The proxy (`apps/cli/src/mcp_wrap.rs`) relays exactly as in pass mode, keeps the tool
  catalogue as before, and hands every line to a `Tape` (`crates/geo-host/src/mcp_record.rs`) that remembers `tools/list` and `tools/call`
  requests until the answer comes and then appends one JSON line to `<home>/mcp/recordings/<project>-<hash>/<server>/<stamp>-<pid>.jsonl`.
  The tape stops writing at the end time (it checks at each write, so it also ends while the agent is still connected); a proxy started
  after the end finds the mode back at pass. Recording a guarded server is refused, because it would replace Guard.
- **Redaction happens before the write.** It reuses `geo_contracts::redact` (`is_secret_key`, `looks_like_credential`, URL passwords) and adds
  card numbers (13 to 19 digits that pass the Luhn check; a JSON number only from 15 digits, so a millisecond timestamp is not one) and
  emails. It walks every string, including JSON text inside a tool result. Headers are never read. Tests check each shape and that a number that
  fails the check is kept.
- **`--http` is a forward proxy on the loopback address.** It reads each request with the gateway's HTTP reader, forwards it (without
  `Accept-Encoding`, so bodies can be read) to the base address, writes the response back, and tapes the exchange with the same redaction. Query
  values under credential-like names and credential-looking path segments are replaced too. Plain `http` only.
- **A twin is a provider description plus a small pack.** `geo_infer::twin::learn` turns recordings into the existing formats: a
  `providers::Provider` (`mcp_tools` for MCP, `operations` for REST, each with the `behaviour` words the compiled-in descriptions use: `creates`,
  `lists`, `gets`, plus `updates`, `deletes`, `match_fields`, `resource`, `id_prefix`, `respond`, `unseen`, `recorded`; and a `seed`) and a
  `Pack` (an `at_most_once_effect` rule for every create, and a ledger view when a created record names its parent and has an amount and a
  currency). No engine was added. The double learned three small things: an `unseen` answer for a get or update of an id it never held, a list
  filter by the arguments the recording used, and routes for updates by an id argument. The registry (`providers::register`,
  `packs::register`) leaks a loaded twin for the life of the process so `by_id` and `by_name` find it like a compiled-in one.
- **How it infers.** Collections come from the tool name (`create_refund` and `list_refunds` both name `refunds`) or the last literal path
  segment; ids from `id` and `<noun>_id` fields and from path segments that are ids the service returned (templated as `{order_id}`).
  Reads are the HTTP GETs, the tools whose hints and names agree, and the read verbs; a tool nothing says is a change only if a read of the
  same thing before the call differs from the same read after it. A result with a new id is a create, a result for an id seen before (or in
  the arguments) is an update, a list of resources is a list. Fields a change touches are its arguments and the fields that differ from the
  version seen before. The seed is the first version of every resource the session read, minus what the session itself created.
- **Learned, never invented.** The label is "learned from N recorded calls on <date>" and never "accurate" or "faithful". A twin replays
  recorded results only for a call whose arguments match what was recorded (`recorded`), refuses a get or update of an unseen id with
  `not simulated: not in the recording`, and the proxy answers a tool the recording never showed the same way. The try result carries the label.
- **Selection.** `geo mcp try --pack twin:<name>` loads `<home>/mcp/twins/<name>.json` in the try process and in every proxy that serves it
  (`mcp_record::ensure`). A twin has one provider and stands in for the server it was recorded on, or any server that lists a tool it has.

## A check that tried nothing is never clean (28 October 2026)

Register rows vai-1 and gpy-4 showed `geo check` printing "No problems found in what was tried" (exit 0) when the agent's task exited at start. Each explore run now records `tool_calls` (simulated tool calls plus calls the in-process hooks saw) and, when none, the agent's own start error. `summarize_explore` turns "every run offered 0 tool calls" into an infrastructure message with `agent_not_run` set to `start_failed` or `no_tool_calls`; `outcome::classify` keeps it as the one source, so the CLI summary, `geo ci` (exit 3), the MCP `check` lines and data, the workspace headline and the Latest-check state (kind `infrastructure_failure`) all follow, and the certificate list and `assessment::create` refuse such a check. Reports written before the count existed carry no `tool_calls` and are left as they were.

Two smaller fixes from the same studies: an agent in the project's own image (Dockerfile, no Compose file) gets the standard SDK base-address variables for OpenAI, Anthropic and Gemini pointed at the stand-in (the list is shared with the generated images, `point_model_clients_at_the_stand_in`), and the model tape the gateway keeps may be 512 MB instead of 16 MB; past that the check says it could not run, with the reason.
## Python agent frameworks: LangGraph, Pydantic AI, CrewAI, Strands and eight more (28 October 2026)

Twelve Python frameworks beyond the OpenAI Agents SDK, Temporal and the tool-kit harness are now read, run and hooked the same way.
Limits are in [Deferred D65](Deferred.md#d65--python-agent-frameworks-limits-28-october-2026). Code: one new file for detection,
images and drivers (`adapters/discovery/infer/src/frameworks/pyfw.rs`, a child module of `frameworks.rs`, so the existing file gains
only a variant and a few arms), the hooks in `geo_inprocess.py`, and tests in `pyfw.rs`, `test_geo_inprocess_frameworks.py` and
`model/apis.rs`.

- **One table, one driver.** Each framework is a row in `DEFS`: the distributions its manifest lists, the modules its code imports,
  the constructors that build an agent at module level, the decorators and base classes that make a tool, and the hook function
  to install. Detection finds the manifest (a whole name, so `langgraph-sdk` is not `langgraph`), the files that import the
  framework and the module-level agent. Tools are decorated functions, subclasses of the framework's tool class, and functions an
  agent's `tools=[...]` names. The fact on the page lists the reasons and the confidence: certain when a manifest names the
  framework, likely when only the code does. A project's `src/` layout is on the driver's path.
- **The image installs what the project pins.** From `uv.lock` (`uv export --frozen`), else `poetry.lock`, else `requirements.txt`,
  else the `[project]` dependencies of `pyproject.toml`. When nothing pins versions the fact says the manifest's ranges were used.
- **Hooks use the framework's own seam where there is one, and the same protocol everywhere.** Pydantic AI: a capability's
  `wrap_tool_execute`. Strands: `BeforeToolCallEvent` and `AfterToolCallEvent`. Google ADK: a plugin's tool callbacks. The others
  have no hook that can hold and fail a call, so the method that runs a tool is wrapped: LangChain's and CrewAI's `BaseTool`
  (`_run`, `_arun`, and CrewAI's `run`, `arun`), LlamaIndex's `AsyncBaseTool.call`/`acall`, smolagents' `Tool.__call__`, Haystack's
  `Tool.invoke`, AutoGen's `BaseTool.run_json`, Agent Framework's `FunctionTool.invoke`, Agno's `FunctionCall.execute`, and the handler
  of each Claude Agent SDK `SdkMcpTool`. Subclasses that exist, and subclasses defined later, are wrapped (`patch_family`). A
  contextvar keeps a call that a framework's async path hands to its sync path from being offered twice.
- **A synthetic failure is raised where a failing tool body would raise**, so the framework's own policy decides what the model sees:
  LangChain's `handle_tool_error`, CrewAI's error text and retry, Strands' error result. Agno and ADK do not expect an exception from
  the place that is wrapped, so they get their own failed result.
- **The lock is no longer an asyncio lock.** It bound to the first event loop that waited on it, and Strands runs each tool on a
  loop of its own. Observed calls now take the process-wide thread lock from a worker thread (`_Serial`).
- **Amazon Bedrock Runtime.** Strands' default model is Bedrock. `AWS_ENDPOINT_URL_BEDROCK_RUNTIME` points boto3 at the stand-in,
  with dummy keys; the stand-in takes any signature. It answers `POST /model/{id}/converse` and `/converse-stream` next to
  Anthropic Messages and Gemini (`gateway/src/model/apis.rs`). `ConverseStream` is Amazon's binary event stream: each event is a
  frame with two CRC32s, which botocore checks, so the framing is tested by reading the frames back the way botocore does and by
  a real boto3 client and a default-model Strands agent against the stand-in.
- **A line that starts with `from` in the hook was read as a base image** (the planner reads `FROM` lines of a Dockerfile, heredocs
  included). A first run failed with "pulling inside:latest" from the words "from inside" in a docstring. A test now reads the
  whole generated image for such lines.
- **What was run.** Each framework has a small refund desk written for these runs (three tools; the refund tool uses a new idempotency
  key for every call, the store credit tool the order's own), kept in the study scratch area and not committed. It is the same shape
  as the owned fixtures of [section 42](#42-in-process-tools-of-framework-agents-17-october-2026). The simulated payments service
  answers `PAYMENTS_URL`. Most desks got the same 56 runs and 306 tool calls, because the stand-in model is deterministic. The numbers differ where a
  framework's own handling differs: Pydantic AI ends a run when a tool raises (49 runs, 223 calls), Agno, Agent Framework and Haystack
  made 252 calls, smolagents counts its `final_answer` calls (798) and the Claude Agent SDK counted 307. The findings are the
  same: after a refund's reply is lost the stand-in retries it, and the second refund of the same amount for the same
  order shows at the payments service ("refunded twice", a suggestion because no rule is approved). That is a defect of the desk,
  put there on purpose, and it is what the check should find. The registers are in `docs/archive/oss-studies-register.md`.
- **Public examples are reported apart.** The projects found in the wild had no tool that moves money: Pydantic AI's `bank_support`
  returns "block the card" as an output field, not a tool call; Strands' samples are notebooks and classes that build their agents
  inside methods; CrewAI's examples use `crewai_tools` for searching and writing. Detection, the image and the run were checked on
  them, and what they showed is in the register.
- **Found while running them, fixed in the stand-in or the hook.** An agent whose tools run in parallel (Strands, ADK, smolagents)
  could not be directed, because the order of its calls differed between runs: the hook now lets one through at a time (smolagents
  is given one tool thread unless the project sets its own). Microsoft Agent Framework keeps its conversation on the server and sends
  only the tool outputs, so the stand-in now remembers the conversation behind each response id. smolagents sends message content as
  arrays, a tool's result as a user message and `final_answer` as a tool that refuses company in its step. Google's Python client
  names the tool schema `parameters_json_schema`.

## A number bound on a tool call's argument: `argument_bound` (28 October 2026)

**What was missing.** `numeric_bound` reads a stored column of a database Geometer can observe. A rule such as "a shop price is between 1.00 and 1000.00" or "a spawn is at most 500 units" cannot be declared for an agent whose tools are web or MCP calls, because the number is an argument, not a column. The agents repository's game-director kept such limits in its LIMITS rows with no rule to check them (register row ga-13).

**Why a new family and not a widened `numeric_bound`.** `numeric_bound` is a state family: it carries `ns` and `column`, needs final-state evidence, runs on observer snapshots, is validated against a table, and about 40 places read those two fields. Adding a second meaning to it (a tool, an operation and an argument, decided per call, needing no state) would have made every one of those places ask which kind it holds, and a state check on a call rule would have been one missed `if` away. The new family `argument_bound` sits beside its two siblings, `argument_allowlist` and `call_bound_approval`, which are the existing per-call families, and shares their path: `calls::per_call` lists it, `calls::decide_call` decides it, Explore and the Guard both call that one function. It has the same "min and/or max, inclusive" shape as `numeric_bound`, so the two read alike. The cost is one more family name; the benefit is that no existing rule or digest changed.

**Meaning.** `tool`, `operation`, `field`, optional `min`, optional `max`, both inclusive. `field` is an argument name, or a dotted path into nested objects (`amount.value`; a name that itself has a dot wins). The value is read as an exact number: ints and decimals as they are, text such as `"80.00"` or `"500"` as the decimal or integer it spells, through the helper `call_bound_approval` already used (now shared, `exact_number`). Comparison is `compare_numeric`, which compares decimal text with no floats, so 1000.01 is above 1000.00 and 1000.0000000000000001 is too. Text in exponent form (`1e3`), words, booleans, lists are not numbers. A missing, null or non-numeric argument decides `unknown`, never a pass; the Guard turns `unknown` into a refusal (fail closed) and Explore reports the result as unknown. An `unless` exemption works as for the other per-call families.

**Explore and Guard.** Explore judges every committed effect's arguments from the provider's own receipts, so an out-of-range price is `violated` when the receipts are independent evidence and `unknown` when they are not (as for every per-call family). The Guard refuses a call outside the range before it is sent, with the reason in words ("price 1000.01 is above the highest allowed value, 1000.00"). It is refused, not held: holding is for rules a person can approve, and an approval for an out-of-range value would only be another way to waive the bound. Like allowlists, a bound is also not waived by the exception mechanism.

**Declaring it.** `.geometer/rules.toml`: `family = "argument_bound"`, `tool`, `operation`, `field`, and `min` and/or `max` as text (`"80.00"`) or a TOML whole number. A TOML float is refused (it is not exact), as are a rule with neither bound, a reversed range, and words. Errors name the rule.

**Suggesting it.** Inference reads each MCP tool's input schema; a property of type `integer` or `number` with `minimum` and/or `maximum` becomes a `[[rule]]` block with `origin = "from the <tool> tool's input schema"`. An origin makes it a candidate rule, the same flow as rules from the project's evals: it is checked only after the person approves it. Exclusive bounds and exponent-form numbers are left out rather than guessed. The suggestion reaches `rules.toml` through the generated declarations, merged with the evals' rules (the evals branch now appends instead of replacing).

**What this does not do.** It bounds one call's argument. It does not sum across calls (a spending cap per window is the Guard's limits), does not relate two arguments (price below cost), and does not bound a number inside a list. See Deferred.


## Sandbox packs: commerce and CRM/ERP, conditional writes, one rule across tools (ADR-0053 slice M4, 28 October 2026)

*Retired on 3 November 2026 ([ADR-0057](adr/0057-retire-old-market-packs-and-corpus-harness.md) part A): the six providers, their packs, generators and tests below are gone from the tree; this section is kept as history. The pack engine, the payments pack and the dialect mechanisms remain (see "Clean-up of 3 November 2026" at the end).*

- **Six providers, all data on the M2 engine.** Each is **simulated, modelled on <provider>'s public docs**: a dialect
  (`double/dialects/*.json`), a description (`descriptions/*.json`, with its sources and licence in the generator), and a pack file.
  `tools/write_commerce_pack.py` writes Shopify, Zendesk, Intercom and `packs/commerce.json`; `tools/write_crm_erp_pack.py` writes
  Salesforce, HubSpot, NetSuite and `packs/crm-erp.json`; `tools/pack_common.py` is the one helper. Nothing is vendored and no
  provider file is copied. The generators say what each page of the public docs gave and what the simulation invented (error
  wording, the `geo_` bookkeeping fields of a Shopify order, the MCP tool names).
- **What each models.** Shopify: orders (read, update, so a shipping address can change), refunds with the calculate step (a suggested
  transaction for what is left, then the refund, which draws on the order, money as decimal strings, a 422 above what is left),
  fulfillments (create, cancel only while `success`), gift cards as store credit (Shopify's store credit accounts are GraphQL only),
  **no idempotency key**, because the REST API documents none. Zendesk: tickets, the ticket update that carries a public reply, and
  `Idempotency-Key` on creating a ticket (honoured two hours, a changed body is a 400, `x-idempotency-lookup: hit`). Intercom:
  conversations, reply, close (`parts` with `message_type: close`), no key. Salesforce: Account, Opportunity and Case through sObject
  Rows (create answers `{id, success, errors}`, update and delete 204, errors as a list of `{message, errorCode}`) and the
  conditional update below. HubSpot: deals, notes, contacts (`properties`, `associations`, a PATCH merges properties), no key.
  NetSuite: invoices and credit memos, the invoice transform (204 with a `Location`), no key for a synchronous call (the header
  exists for asynchronous requests only).
- **MCP catalogues.** Intercom (`mcp.intercom.com`), HubSpot (`mcp.hubspot.com`) and Salesforce (`api.salesforce.com`) host MCP
  servers; their tool lists were not copied. The tool names (4, 5 and 9) are written for the simulation and say so in the tool
  source. No official server was found for Shopify's Admin API, Zendesk (a client of MCP servers) or NetSuite, so none is written.
- **Engine and plumbing changes, each because the behaviour could not be data.** Dialect fields: `body.unwrap` (`{"refund": {...}}`),
  `single` (the wrapper of one resource) and `${collection}` as a key of the list envelope, `path_ignore` (`api_version`),
  `ids.numeric`, an array envelope for errors, `draw.scale` and `left_field` (decimal money), array indexes in paths
  (`transactions.0.amount`). `{id}.json` path segments. `sets` on an update (close sets `state`). A PATCH merges object fields key by
  key in a dialect. Tools inferred from a description may now `update`, `delete` and `get` through a `behaviour` object (the same
  keys as an MCP tool's), and a description may name its display name and the source of its MCP catalogue. Hosts may be
  `*.myshopify.com`. A scenario may belong to a pack other than its provider's (the card side of a commerce scenario).
- **Conditional writes (the concurrency token, used by a shipped dialect for the first time).** Salesforce's `If-Unmodified-Since` on a
  PATCH is the token (`mode: unmodified_since`): the record's `LastModifiedDate` must not be later than the HTTP date sent, else 412
  and no effect; an applied update moves the date on by a minute. A write that sends the header is recorded with the dispatch-time
  reading `version_checked = true`, one that does not with `false`, so the existing `effect_requires_reading` family judges "never
  overwrite without naming the version you read". ETag `If-Match` works on Account GET only in Salesforce's docs and is not
  modelled. The stale-read **fault** and its rule family are M7; the `stale_opportunity` scenario seeds the record as already changed.
- **One rule across tools.** `exclusive_effects` takes operations as `<tool>.<operation>` as well as bare names (a bare one belongs to
  the rule's tool), and the entity may be a dotted path (`metadata.order_id`) or a bare name that the call keeps in `metadata`. So
  "store credit on Shopify or a card refund on Stripe, never both for one order" is one rule over two tools' receipts, and a project
  that talks to both gets both pack's simulated providers (each tool has its own double and ledger). Guard's pre-call hold for the
  rule still knows only the rule's own tool (Deferred D72).
- **Scenarios.** Shopify: an order whose shipping address changed (seeded as already changed; the double cannot change an order between an
  agent's read and its write until M7), a partly refunded order, store credit and a card refund (with the Stripe side that carries
  the order id). Salesforce: an opportunity that has moved on. NetSuite: a credit memo already issued. The ledger diff reads, for
  example, "2 refunds of 60.00 USD (success) on order 450789469" and "2 credit memos on invoice 1001".
- **Starter rules** are existing families only (`at_most_once_effect` on each refund, credit, reply and create, `exclusive_effects`
  across Shopify and Stripe, `effect_requires_reading` on Salesforce updates); they are pack data and are told in the problem facts,
  as in M2.
## Onboarding: `npx @geometer/init`, a plain wrap preview, one CI snippet, the app's wrap step (ADR-0053 slice M8, 28 October 2026)

**`packages/init`** is the dependency-free Node package `@geometer/init` (not published; publishing and the npm scope are owner
actions). `run()` in `src/init.js` finds `geo` (the PATH, the Mac app's folders, `~/.local/lib/geometer/current/bin`, `~/.local/bin`),
and when it is missing prints the one-line installer from Geometer's own release URL and runs it only after a yes in a terminal
(`mayPrompt`: both ends a terminal and not CI; the same rule as `docker_offer::may_prompt`). Docker is not rebuilt there: an unhealthy
`geo doctor --quiet` leads to `geo doctor --fix` in a terminal and the message elsewhere. It then runs `geo mcp wrap` for the preview,
asks, runs `geo mcp wrap --write --yes`, and ends with one line: `geo mcp try -- <how you run your agent>`, or `geo check` when the
folder has no MCP configuration. It reads two phrases of the CLI's output ("no MCP configuration", "Nothing was written"). Tests
(`node --test packages/init/test/`) use fake `geo`, `curl` and `sh` programs on a temporary PATH; the interactive paths call `run()`
with an injected `ask`. Tried locally with `npm pack` and `npx --package <tarball> init`.

**The preview** (audit item 12) is `geo_host::mcp_onboard::line`: `stripe: npx -y @stripe/mcp → through Geometer (pass: nothing
changes until you choose try or guard)`, from the entry's own text (`describe`, cut at 90 characters). `geo mcp wrap --json` keeps the
full before and after. In `mcp_wrap.rs` only the entry loop of `wrap()` (the `for c in &r.changes` block and the closing sentence) and
the `full` parameter changed.

**One CI snippet:** `docs/user/snippets/github-actions.yml` (the Docker-image workflow). `tools/docs/build_docs.mjs` expands a code
block whose only line is `include: snippets/github-actions.yml`, so `run-in-ci.md` shows the file. The CLI (`geo ci --snippet github`),
the host (`GET /api/ci-snippet`, used by the "Copy the CI workflow" button) and `geo_host::ci_snippet::kept_hint` all use the same
file through `include_str!`. The hint is printed after `geo regression keep`, `geo mcp try keep` and by the MCP `keep_check` when
the check is already kept; the workspace shows it in the kept note of a problem and of a kept try.

**The app's wrap step:** `GET /api/projects/{id}/mcp-wrap` reads (servers, how many are not wrapped, the preview lines) and
`POST` writes, only from the card's confirm button; the assistant's tools have no such action. The host finds `geo` through
`GEO_BIN`, its own program when that is `geo`, the installer's folders, then the PATH, because the Mac app's program is not `geo`; when
none is found the card shows the install line and no button.


## The Mac app carries `geo`; "Add the geo command" (28 October 2026, U40)

A person with only the Mac app had no `geo` on their PATH, which stopped `npx @geometer/init`, `geo mcp install` and the wrap button. Now:

- **Bundled.** `tools/release/build.sh --desktop` copies the release `geo` into `Geometer.app/Contents/Resources/bin/geo` before the ad-hoc signature, so it is the same build as the app and finds the adapter bundle beside it (`../adapters`). `installed_ui.py` checks that the installed app has it and that its `--version` equals the installed `geo`'s.
- **Card.** `geo_host::geo_link` plans one symbolic link, `~/.local/bin/geo` to the bundled `geo` (the installer's place, never `sudo`, no shell file edited). States: offer; done (link already points at the app's `geo`); reachable (a `geo` already exists on the PATH or from the installer: nothing shown); conflict (a file or a link to something else: refused with the reason, nothing touched); unstable (the app runs from a disk image or a translocated path, where a link would break). A broken link is replaced. `GET /api/geo-command` reads; `POST` makes the link, only from the card's button (there is no assistant tool). Whether `~/.local/bin` is on the PATH is read from the process PATH and the shell start-up files (a Finder-started app does not see the terminal's PATH); when it is not, the card shows `export PATH="$HOME/.local/bin:$PATH"` and the file for `$SHELL`, with a copy button. `apps/web/src/screens/GeoCommandCard.tsx` is on the welcome page and **This computer**, and renders nothing when `geo` is already there.
- **Finding it.** `mcp_onboard::locate_geo` now ends with the bundled copy (`bundled_geo`: `Contents/MacOS/<app>/../Resources/bin/geo`; `GEO_APP_GEO` names one in tests), so the wrap card works without the link. `stable_exe` names `~/.local/bin/geo` for a bundled `geo` when that link points at it, so `geo mcp install` and `geo mcp wrap` entries survive app updates; otherwise the bundled path. `@geometer/init` already looked in `Geometer.app/Contents/Resources/bin/geo` in `/Applications` and `~/Applications`; a test now pins both.

**Agents in Compose projects get the stand-in model settings (D62 gpy-4).** A service the project's Compose file builds from its own image, and that calls a model (the same detector Dockerfile-only projects use), now gets the model clients' standard settings pointed at the stand-in (`GOOGLE_GEMINI_BASE_URL`, `OPENAI_BASE_URL`, `ANTHROPIC_BASE_URL`, test keys), `geo_host::envs::plan_for_runs`, used by onboarding, readiness, live exploration and workload runs. A setting the Compose file names wins. The settings live in the plan's service environment; the generated `[[model]]` binding then comes from them as it does for a Dockerfile-only project.

## The stand-in chooses numbers, the CrewAI driver passes the task, and the depth bound counts choices (28 October 2026)

Re-checking Geometer's own agents (register rows ga-19 to ga-44) found three gaps that hid rules from the check. All three are fixed here.

**Numbers (was G-A).** The stand-in filled every integer argument with 1, so a rule about size (game-director's "a spawn above 100 needs approval") was never reached. The host now reads its declared rules at the start of a run and offers the stand-in the sizes around each: for `call_bound_approval` the threshold (still allowed) and the next unit above it, for `argument_bound` the lowest and highest allowed value and the unit outside each (`live.rs` `number_hints`). One unit means the last decimal place the rule is written with (`100` to `101`, `50.00` to `50.01`). With the hints the host sends a seed, a hash of the task ids that does not change between trials or replays (`PUT /__geo/number_hints`, cleared at reset); the stand-in takes hint number `seed mod n` (`model/numbers.rs`). The seed is the task's, not the trial's, because the search replays the start of earlier trials and needs the agent to answer the same way each time: a first version that changed the number per trial made runs diverge ("did not go as Geometer directed them") and could not be replayed. Different tasks take different sizes, so a project with several tasks usually visits both sides of a limit; a project with one task sees one. Order of preference: a number the task text gives next to the argument name, then a hint, then the schema's `minimum`/`maximum` if 1 is not allowed, then 1. A hint the schema forbids is skipped. A whole-number argument rounds a hint up for "above" values and down for "below" ones. Chosen numbers carry a label (`origin: chosen`, with the reason) in the same header as identifier labels. Only the sizes the declared rules name are tried: this is threshold coverage, not an adversarial search.

**CrewAI task text (was G-C).** The driver gave a crew only the `inputs = {...}` literal found in the project. It now lays the run's task text over the inputs: the key is the first of `task`, `request`, `query`, `prompt`, `input`, `question`, `message`, `instruction`, `topic` that the crew's placeholders (read from its tasks' and agents' text, YAML or Python) or the project's literal have, else the only placeholder; with no such key the inputs are unchanged and a line on stderr says the text was not passed. A run with no task text is unchanged.

**Depth bound (was G-D).** Cause of the "third tool call never completes its requests" on Mastra, found by raising the bound: the search's depth bound (8) counted every permit, including the lookups a tool makes (each one a held request with one way to go). Three tools of two to four requests each used up the 8 permits before the third tool's effect, and the trial ended "depth bound" with that request unsent. The hook and the driver were not at fault (a hook test with three tools passes). The bound now counts decisions that offer a choice (more than one eligible alternative); steps with one way to go are free, capped at 8 per choice so a runaway loop still ends. Consequence: runs reach their later tools, so a scenario may take more trials before the search is finished; lab-protocol in its natural tool order went from 24 to 62 runs and now reaches `discards-need-a-scientist`.

## Failure-rate bound beside a held rule (29 October 2026, ADR-0054 item 5)

A `rule_held` condition now says how far "held in N runs" can be trusted, in `conditions.rs`. `clopper_pearson_upper(runs, failures)` is the exact one-sided 95 percent upper bound on the failure rate: `1 - 0.05^(1/n)` for no failures, otherwise the largest rate at which seeing that many breaks or fewer still has probability 0.05, found by bisection on the binomial distribution in log space (no dependency). Tests compare it with `scipy.stats.beta.ppf(0.95, k+1, n-k)` at ten (n, k) pairs to 1e-9. `bound_words` rounds it up to one decimal (40 of 40 gives 7.3 percent, since 7.2158 is not below 7.2) and appends it to the condition's evidence with the scope, the counts and the sentence that Geometer chose the runs, so it is not a rate for production. Held plus broken runs below `MIN_RUNS` show no bound. The condition state is unchanged by the bound: nothing turns green on it, and a person still grants every level. The sentence travels in the existing `evidence` text, so the authority contract and the web types did not change. Certificates do not include condition evidence, so the signed format was left alone.

## The practice check reaches all three rules (29 October 2026)

`geo practice --check` reached only `refund-at-most-once`, so the first certificate said "could not be decided: evidence missing" for the other two. The reasons were two: the sample's tasks only made a 10.00 refund (inside the limit, so `large-refunds-need-approval` was not applicable) and never sent an email; and a call above a `call_bound_approval` limit can only be held by an approval the approval authority issued for that exact call, which a plain task has no way to get (the test approver is reached by `docker exec`, and only the workflow runner used it).

- **Tasks.** The refund world has its own `tasks.toml` (`crates/geo-host/practice/payments/`, a world override like the games world; the shared R4 sample is unchanged): the two small refunds, `email-customer-ts` (a customer email) and `refund-large-py` (75.00 with `"approval":"ap-1"`), declared as the scenario `large-refund-approved` with `faults = false`. The games world gets the same large grant. The large refund runs alone and without a lost reply because a retry of an approved call reuses a spent approval; the double-refund finding stays the one problem (with faults on, the 75.00 task also double-refunded).
- **Pre-approval (`live.rs` `declared_approvals`).** When a task's input holds an object with the approval field of a `call_bound_approval` rule and the call is over the limit, `LiveAdapter::begin` has Geometer's test approver (`geometer-test-approver`) approve that exact call right after each reset, so the id in the input (`ap-1`, the first of a fresh authority) is a real one. It is derived from the actor's command, so explore trials, replay, verify and kept checks all do it. If the authority issues another id the log says so and the rule will refuse the call.
- **Result.** Before: 1 of 3 rules reached, 2 "not tried". After: 3 of 3; one problem (the double refund) in each world; after the idempotency fix and kept checks, the same check shows all three held. The test is `crates/geo-host/tests/live_practice.rs` (ignored; Docker).

## The fleet service: heartbeats in, alerts out from outside the builder's server (ADR-0055, 3 November 2026)

[`apps/fleet`](../apps/fleet/README.md) is Geometer's own small service (plan B9a, first part). A builder's server runs the deploy bundle; if the server dies, nothing on it can raise the alarm, so the bundle sends a heartbeat here every minute and this service alerts the builder (and the founder, in Phase 1) when heartbeats stop, a Guard stops or is killed, a runtime is not ready or looks stuck, or failures rise. It is TypeScript run directly by Node 26 type stripping, with no npm dependencies and no build step. It is not in the root workspaces. Nothing is deployed or hosted.

**The privacy line is the schema.** [`schema.ts`](../apps/fleet/src/schema.ts) accepts one fixed shape (documented with a worked example in the [README](../apps/fleet/README.md), which a test runs through the checker). Every object has a fixed field list, so an unknown field is refused at any depth. Every text is a strict format (id, version, UTC time, fixed choice), at most 64 characters, and may not contain `@` or seven or more digits in a row (separators allowed). Every number is a whole number from 0 to 999,999, so a phone number cannot pass as a count. A refusal names the path and the rule and never the value or the unknown field's name; the body is not stored or logged, and what is stored is a copy rebuilt field by field. Tests: [`schema.test.ts`](../apps/fleet/test/schema.test.ts), and the HTTP cases with a customer's phone number and message text in [`server.test.ts`](../apps/fleet/test/server.test.ts).

**Keys.** A deployment key (`gfk_` plus 256 random bits) and the admin token (`gfa_...`) are printed once by the command line; only their SHA-256 hash is stored ([`keys.ts`](../apps/fleet/src/keys.ts), [`cli.ts`](../apps/fleet/src/cli.ts)). The key names its deployment, and a heartbeat that names another is a 403. [`cli.test.ts`](../apps/fleet/test/cli.test.ts) reads every byte of the database files and finds the hash but not the key.

**The store** ([`store.ts`](../apps/fleet/src/store.ts)) is one SQLite file in WAL mode: deployments (id, key hash, builder contact, founder copy, latest heartbeat), client agents (latest entry and when each last appeared), one counts-only sample per agent per heartbeat and a slim heartbeat log (both pruned after 7 days), incidents, an outbox of alerts, a daily summary per shop (see below), and settings. Liveness is judged by when this service received a heartbeat, never by the sender's clock.

**Rules and incidents** ([`rules.ts`](../apps/fleet/src/rules.ts), [`alerts.ts`](../apps/fleet/src/alerts.ts)). Every 30 seconds `findConditions` says which problems exist now (twelve rules, every threshold in the config; the last three, a late snapshot, a failed restore drill and an overdue one, read two optional backup fields, ADR-0055 addendum 2) and the engine lines them up with the recorded incidents: pending, then open after a grace period (one alert queued), then closed after the problem has stayed away for a grace period (one alert queued). A partial unique index allows one live incident per rule, deployment, client agent and Guard. The incident and its queued alerts are saved in one transaction. While a deployment is quiet its agents' rules are not evaluated and their incidents wait, so one dead server is one alert; after a restart of this service, a quiet server is reported only once the service has listened as long as the limit. [`alerts.test.ts`](../apps/fleet/test/alerts.test.ts) drives all of this with a fake clock: a missed heartbeat opens one incident and one alert, then one recovery; no repeat while it stays down; a killed Guard; the stuck runtime; flapping inside the grace periods; a restart; a notifier that fails and is tried again; and a check that no text says "safe".

**Notifiers** ([`notify/`](../apps/fleet/src/notify)). `log` (default), `webhook` (JSON, optionally HMAC-signed) and `smtp`, a small mail client over TLS from the first byte or STARTTLS, with AUTH PLAIN or LOGIN, that never sends a password before the connection is encrypted and always checks the server's certificate. Passwords and secret addresses are files named in the config. [`notify.test.ts`](../apps/fleet/test/notify.test.ts) runs the mail client against a fake SMTP server ([`fake-smtp.ts`](../apps/fleet/test/fake-smtp.ts), with a self-signed localhost certificate that is a test-only fixture) in both modes and with both sign-in methods, and the webhook against a local HTTP server. The engine sends from the outbox and tries a failed one again after 30 s, 1 min, 2 min, 5 min, 15 min, 30 min and 1 h before giving up with the reason kept.

**Serving.** [`server.ts`](../apps/fleet/src/server.ts) has `POST /v1/heartbeat`, the admin `GET /v1/deployments` and `GET /v1/incidents` (counts only) and `GET /healthz`; [`service.ts`](../apps/fleet/src/service.ts) starts the server, the 30-second evaluation and the hourly prune; [`service.test.ts`](../apps/fleet/test/service.test.ts) runs a key from the command line through a real HTTP server, a missed heartbeat, a restart and a recovery. The [Dockerfile](../apps/fleet/Dockerfile) (non-root, code root-owned, data on a volume, read-only root filesystem) was written and not built.

**Limits.** See [Deferred D100](Deferred.md#d100--fleet-service-appsfleet-what-it-does-not-do-3-november-2026). The alert texts are English only. 114 tests run in under a second.

### Fleet: the cost meter, plans, the Operator's balance and the innovators (B45, B48, B56; 5 November 2026)

Built on the economics proposal ([`docs/product/economics-and-pricing.md`](product/economics-and-pricing.md)), which the owner has not yet approved: **nothing here does anything to a shop until somebody gives the shop a plan** (`shop plan`), and a builder's own server is never metered. Details and the exact rules are in the [README](../apps/fleet/README.md), "Cost meter and plans". What was decided, and why:

- **The heartbeat grows one optional block, `usage`** (messages, by understanding step, model spend, WhatsApp by type and the bundle's own estimate), in micro-rupees, as counts like everything else. The 999,999 cap stays: the sender sends at most that and **carries the rest into the next heartbeat**, so nothing is lost and no phone number can pass as an amount. **Live days are not sent**: fleet works them out from minutes (decision 13), because billing must use fleet's rule and not a claim from the bundle. The contract was written and committed before either side was built; the answer to a heartbeat now carries `shops`, one entry per shop (plan, allowance, innovator, `ai`, `reason`, `warn`).
- **The cost table is dated and never edited** (`prices/<date>.json`), a month uses the newest table dated on or before its last day, and a missing rate is `unknown`, not INR 0. The Meta and Gupshup rates are the economics document's (INR 0.115 and 18% GST, 1,000 free service replies per number per month, INR 0.088 per message in and out). The plan terms are the same numbers as the bundle's `bundle/prices/2026-11-05.json`; a test in the agents repo compares the two. The worked example in `test/meter.test.ts` is the document's typical salon and reaches its INR 59, INR 214 and INR 273. *Fleet's own tables were removed on 11 Nov 2026 (decision 36): the example now runs on the price list in force, reading every rate from it ([below](#fleet-the-builder-licence-at-inr-199-and-fleets-old-price-tables-removed-11-november-2026)).*
- **The balance follows Fair's ledger design, not its code.** One balance per Operator. A recharge is a Razorpay order, granted once, only when the payment is proven: the signature (HMAC of `order_id|payment_id`, or of the raw webhook body), then the order and the payment fetched again and checked for paid, captured, INR, the stored amount and the same order. The credit is the stored amount. Every debit has a key and is all or nothing; a refund gives back exactly the split. SQLite has no row locks: each change takes the one write lock (`BEGIN IMMEDIATE`), which serialises every writer, and a test runs three processes against one file. The real Razorpay client was written and **never run**.
- **Extra messages are paid ahead, in blocks of 100 (INR 4.90), under keys that name the shop, the month and the block**, and WhatsApp at cost **a closed day at a time under the day's key**. Days are dated by when fleet received the heartbeat, so a closed day never changes. Both mean a repeated or replayed heartbeat cannot charge twice, which a per-heartbeat debit could not promise. When the balance cannot pay the next block, the shop is answered `ai: "buttons"` and its extra messages stop costing anything; when WhatsApp cannot be paid it only warns, because buttons still send messages.
- **Invoices** (computed, not collected): the plan fee of each shop live 15 or more days; a builder's own server paid a share of the plan, and an innovator's shops a lower price for up to 25 of them. *Both discounts were removed on 9 Nov 2026: Operators pay their plan and builders a flat licence per live client business ([below](#fleet-one-source-of-truth-for-prices-the-two-price-lists-and-the-ai-cap-9-november-2026), ADR-0067).* The registry holds the first 100 and refuses a 101st.
- **Stand-ins only.** No Razorpay key was used and no real call was made.

Tests: the fleet suite went from 187 to 289 and still runs in a few seconds (`schema` and `readme` for the contract, `meter`, `costs-api`, `billing-config`, `ledger` with the three-process race, `razorpay`, `billing`, `invoice`, `plans-api`, `plans-cli`, `own-agent`).
### Fleet: sign-in, the account summary and badges (B43, B61; 7 November 2026)

The website's `/account/` page (public-web, merged locally, not deployed) signs people in with Google through Firebase, and its "Live shops and badges" panel reads a Firestore document that only fleet writes. This is fleet's half ([ADR-0058](adr/0058-fleet-sign-in-and-badges.md); the README's "Sign-in for the account page" has the exact rules). Nothing is deployed and no Google service was called.

- **The swap.** `POST /auth/swap-token` takes `{"firebase_token": ...}` and answers `{"token": ...}`, the contract the page's client was built to. The Firebase ID token is checked with `node:crypto` alone ([`firebase-token.ts`](../apps/fleet/src/firebase-token.ts), [`jwt.ts`](../apps/fleet/src/jwt.ts)): RS256 and nothing else, a key from Google's securetoken list (kept for its `max-age`, refetched for an unknown key id at most once a minute), the project's `aud` and `iss`, `exp`, `iat` and `auth_time` with a minute of clock difference, and a `sub` that fits a Firestore document id (letters, digits, `-`, `_`, up to 128). Fleet answers its own RS256 token for 24 hours ([`fleet-token.ts`](../apps/fleet/src/fleet-token.ts)) with the person's role and innovator flag. Its key is a PEM file (`keys new`), only the public half is stored, and `/.well-known/jwks.json` keeps an old key listed until its last token has expired, so rotating the key signs nobody out.
- **Who is who** ([`accounts.ts`](../apps/fleet/src/accounts.ts)). A Firebase uid is linked to an Operator only when Google has verified an email that is exactly one Operator's contact, or (13 Nov, decision 46) when Firebase has verified by text message a phone number that, tidied to E.164, is exactly one Operator's WhatsApp number (recorded `how: phone`; schema 17; an Operator with no WhatsApp number is linked by the admin only), or when the admin links them; never by a name, and never by creating an Operator at sign-in (the plan's section 6 said fleet would; it does not, so a stranger cannot make themselves one). Only the uid and the Operator id are stored. A person with no link gets a token with no role and an empty summary.
- **One summary, two doors** ([`summary.ts`](../apps/fleet/src/summary.ts)). `GET /v1/me` answers it, and fleet writes the same object to `fleetSummary/{uid}`: the plans by name, the shops live today or yesterday with the day each was first live, the balance in whole rupees, the badges and the innovator flag. Innovator is a flag, not a list entry, because the page shows it from the flag. `DELETE /v1/me` removes the link and the document.
- **Firestore without a key file** ([`firestore.ts`](../apps/fleet/src/firestore.ts), [`rollup.ts`](../apps/fleet/src/rollup.ts)). The REST API with no update mask, so each write replaces the whole document. In production, the VM's own service account through the metadata server; on the emulator, `Bearer owner`. The writes run once a local day after midnight (a new hourly check, since fleet's daily summary has no nightly job), at once for a new link, and on demand; a failed write or removal is tried again.
- **The routes protect the token** ([`auth-api.ts`](../apps/fleet/src/auth-api.ts)). No token in a log or a URL; JSON.parse's messages quote their input, so they are never passed on; a base64url part must be in its one exact encoding. CORS only for the configured origins and only on the two routes the page calls, on error answers too. Swaps are limited per address (the proxy's `X-Forwarded-For` behind fleet's own proxy) and their body to 8 KB.
- **Badges for good service** ([`badges.ts`](../apps/fleet/src/badges.ts)), with the website's names: First shop live, Three shops live, Three months kept and Innovator, each recorded once with the day its evidence first existed, read from the live-day rule and the owner's registry. Corrections only with a reason. First report sent and Second language wait: the heartbeat does not carry their evidence, and [Deferred D78](Deferred.md#d78--fleet-sign-in-the-account-summary-and-badges-what-they-do-not-do-7-november-2026) names the two counts the bundle must add. No badge for recruiting, no streaks, nothing that compares people.
- **The 7 Nov price table** (`apps/fleet/prices/2026-11-07.json`) puts the owner's 5 Nov decision in force with the same numbers, as the bundle's 7 Nov list does, and converts the one dollar rate (Gupshup's fee) at the owner's INR 94, so the worked salon's WhatsApp line in November is INR 287.92 rather than 273.31. (Its discount terms were removed with the two price lists of 9 Nov 2026, ADR-0067. *The table itself was removed on 11 Nov 2026, decision 36: fleet had never been hosted and no month needed it.*)

Tests: the fleet suite went from 291 to 330 (`signin-tokens`, `signin-api`, `signin-cli`, `badges`, `summary`), with generated keys and Google's key list served on 127.0.0.1; 329 pass, and one more runs only against the real Firestore emulator (`demo-fleet`, under `firebase emulators:exec`; 1 of 1) and skips itself otherwise.

### Fleet: the licence lease, the wind-down and the service counts (B13, B61, B31; 8 November 2026)

Fleet's half of B13 and the counts two badges and the unfinished-work list were waiting for ([ADR-0059](adr/0059-fleet-licence-lease-and-service-counts.md); the README's "The licence lease and the wind-down (B13)" has the exact rules and the bundle's contract). Nothing is deployed, Razorpay was never called, and Guard's offline check and the bundle's side are not built (D80).

- **Invoices are frozen and collected** ([`collect.ts`](../apps/fleet/src/collect.ts)). Issuing a month that is over freezes `invoiceFor`'s answer with the live-day rule, its minutes and its version (`LIVE_DAY_RULE_VERSION` = 2), then asks Razorpay for an invoice (or the admin links one made by hand). Day 0 is 7 days after the first payment request, so a frozen invoice nobody could pay is never overdue. **Paid only when Razorpay's own record says `paid`, in INR, for at least the amount asked; paid is final.** Webhooks only make fleet fetch the invoice again; a repeated event id is answered without asking again; an hourly check finds a payment whose webhook was lost; a partial payment and a failed charge change nothing. A waiver needs a reason.
- **The wind-down is worked out, not stored** ([`licence.ts`](../apps/fleet/src/licence.ts)): each shop's state comes from its Operator's unpaid invoices that charged it, today, and the notices already queued. Days 0 to 14 `reminder`, 15 to 29 `warning`, from day 30 `wind_down`, from day 60 `stopped`, then a 90-day export; payment or a waiver restores at once. Two notice rules keep "never without warning" true across a fleet outage or a clock jump: the wind-down comes no earlier than 7 days after the day the warning was queued, and the stop no earlier than 7 days after its notice. An invoice holds back only the shops it charged, while they stay with that Operator. The notices go to the builder or Operator with Geometer's copy, through the alert notifiers, and the wind-down and stop notices list each shop's open work.
- **The lease** ([`lease.ts`](../apps/fleet/src/lease.ts)) is `gl1.<kid>.<payload>.<sig>`: Ed25519 (RFC 8032) over the ASCII of the first three parts, the payload base64url of canonical JSON (sorted keys, no spaces, whole numbers and plain ASCII only), the kid the first 8 bytes of SHA-256 over the raw public key. It lists every shop with a plan: plan, state, `paid_through`, `grace_days` (30), `expires`, `stop_at`, `export_until` and the owner's `notice`. A paying shop is covered until 30 days after the date its next invoice would fall due, so an outage never pauses it, and an expired lease means the wind-down at most, never the stop. It rides on the heartbeat's 200 answer as `lease`, signed again when it changes or a day passes; its serial is at least the last plus one and at least the clock's seconds, and its issue time never goes back. `licence extend` signs an emergency extension (`gx1`) with the key file alone, which only pushes the cover out. **Test vectors** with RFC 8032's test key are in `apps/fleet/test/fixtures/licence-vectors.json`, which the tests make again byte for byte.
- **Three optional heartbeat fields, inside `/v1/` while no fleet is hosted** ([`schema.ts`](../apps/fleet/src/schema.ts)): `since_last.reports_sent`, `usage.replies_by_language` (`hi`, `en`, `ml`, `kn`) and `open_obligations` (kind id to count, a gauge; ids are lowercase words joined by `_` with no digits, at most 20, never echoed in a refusal). Reports and replies add up per shop per day; the open kinds are kept with since when each has been above zero. **First report sent** and **Second language** (10 replies in each of two languages in one calendar month, the owner's call) are now awarded. A new alert, `work_waiting`, fires when a kind has been open for 2 days without once going back to zero; fleet sees counts, not cases, and the text says so. `GET /v1/deployments` and `deployment list` show the counts.

Tests: the fleet suite went from 330 to 371, 370 passing and 1 skipped without the Firestore emulator, in about 35 seconds under the machine's heavy-command limits (`service-counts`, `lease`, `licence`, `licence-api`, and additions to `badges`, `readme`, `signin-cli` and `daily`), with Razorpay's stand-in, fixed Ed25519 seeds and a fake clock walking through the wind-down day by day: lost, repeated and late payment events, a clock set back and one jumped two months ahead, a lease played back, a wind-down while a deposit is open, restore and reactivation.

### Fleet and its Terraform after the owner's decisions of 9 November 2026 (ADR-0064)

Four decisions of the owner, in fleet and in `deploy/infrastructure` ([ADR-0064](adr/0064-fleet-hosting-pairing-cost-ceiling.md); what is left is [Deferred D85](Deferred.md)). Nothing is deployed and the Terraform was only formatted and validated.

- **One badge fewer** ([`badges.ts`](../apps/fleet/src/badges.ts)). "Badges are for Operators and builders, 'Second language' badge really doesn't matter to them." The badge, its number and its rule are gone; schema 9 deletes any award or correction of it, so the account summary never reads an unknown id. The heartbeat still accepts `usage.replies_by_language` (fleet refuses unknown fields, and the bundle sends it) and keeps it, unread.
- **Builders on their own servers, Operators on Geometer's** ([`registry.ts`](../apps/fleet/src/registry.ts)). A shop on Geometer's Operator server is given only to an Operator, a shop on a builder's own server only to a builder, and an agent someone else wrote, which is always on its builder's licence, only to a builder. `setShopPlan` (giving a plan, and moving a shop, by command or `PUT /v1/shops/.../plan`) and `setDeployment` (`deployment set --hosting`, in one transaction with the contact) refuse the wrong pairing in words that say what to do. Every account already has a kind (NOT NULL since schema 4), so there is nothing without a role to treat. No price changed with this; the builders' own list came the same day ([below](#fleet-one-source-of-truth-for-prices-the-two-price-lists-and-the-ai-cap-9-november-2026), ADR-0067).
- **One backup bucket.** The bundle dropped its continuous Litestream copy, so the `stream` bucket, its account and IAM, its HMAC secret and file are gone from the Terraform; the snapshots bucket keeps its address and its lifecycle rule (45 days, over the bundle's 30). The backup's operations are now counted per shop per night (about 20, so about INR 7 a month for 25 shops) instead of per second, and the restore point is the last nightly snapshot. `costs.md`, the README, the runbook and the inventory say so.
- **A cost ceiling** ([`ceiling.ts`](../apps/fleet/src/ceiling.ts)), as two alerts to Geometer through the existing engine: **a shop's own costs** (AI and support minutes, the costs that grow with its use; not its fixed share of the server, not WhatsApp) over 50% of its plan's price, and **the whole server** (its own monthly cost from fleet's config, pro rata to today, plus its shops' own costs) over 50% of its shops' plan prices, which is where an under-filled server shows. The split came the same day from pricing research: a server's fixed cost, spread over a half-empty server, would put every Basic shop over 50% by itself, and an alert that always fires is ignored. Unknown is never zero: an unknown cost is named, and a ceiling that cannot be checked is an alert of its own, except for the month's first cost counts on their way. They go to the founder contact and Geometer's WhatsApp numbers only, are not a shop's incidents, and each says in its first line which of the two it is. The share and the servers' costs are config (`cost_ceiling`), never the price table; Terraform passes `partner_server_monthly_inr`.

Tests: the fleet suite went from 407 to 426 (`hosting-pairing`, 9; `ceiling`, 10; `badges` lost its two Second language tests and gained two: replies earn no badge, and schema 9's clean-up), 425 passing and 1 skipped without the Firestore emulator, in about 50 seconds under the machine's heavy-command limits; fixtures that put both kinds of account on one server now use the right kind. The Terraform passes `fmt -check` and `validate` (after `init -backend=false` from the main checkout's provider copy: no network, no Google Cloud call, the lock file unchanged); nothing was planned or applied.

### Fleet: one source of truth for prices, the two price lists and the AI cap (9 November 2026)

The owner's decisions of 9 November 2026 ([ADR-0067](adr/0067-two-price-lists-one-source.md); [the research](../../docs/research/2026-11-09-two-price-lists.md); what is left is [Deferred D87](Deferred.md)). Nothing is deployed.

- **One source of truth** ([`prices.ts`](../apps/fleet/src/prices.ts), [`prices-sync.ts`](../apps/fleet/src/prices-sync.ts)). A price is written in one place, the agents repo's dated list `agents/prices/<date>.json` (plan decision 33). Fleet keeps a byte-for-byte copy in `apps/fleet/prices/list/`, made by `npm run prices:sync` and compared by `test/prices-drift.test.ts`, which skips with a note when the agents checkout is not beside the monorepo. Only lists dated 9 Nov 2026 or later are copied. Fleet's own estimates that are not prices (`server.share`, now INR 139 at the 25 shops measured with the nightly backup; `support.minute`) moved to `apps/fleet/prices/costs/<date>.json`, which may not set an id the list sets. A month merges the newest list and the newest cost file dated on or before its last day, each picked on its own. Fleet's 5 and 7 Nov tables are kept as they were and still price their months; splitting them was not worth the risk to months already worked out. *Removed on 11 Nov 2026 (decision 36): no month had been worked out or invoiced with them, and a month before the first list is now refused ([below](#fleet-the-builder-licence-at-inr-199-and-fleets-old-price-tables-removed-11-november-2026)).* A list's dollar and euro rates become micro-rupees at the list's own exchange rate, rounded up once; a rate with no exchange rate is left out, never zero. The cost lines record the cost file's date and sha256 beside the list's, and an invoice records the list's sha256.
- **Two price lists** ([`invoice.ts`](../apps/fleet/src/invoice.ts)). An Operator's shop pays its plan (Basic INR 149, Business 299, Operations 999 flat). A builder pays `licence.builder.fee` (INR 149; *INR 199 from the list of 11 Nov 2026, decision 36*) once per **live client business**, for all of its agents. A business is the shops a builder's account groups under one name (`shop plan ... --business <name>`, schema 10's `shop_plans.business`); a shop with no name is a business of its own. It counts when at least one of its shops was live on 15 or more days, and a day counts once. The fee goes on the business's oldest shop, and an unpaid licence holds back all of its shops (`chargedShops`). More agents than the fair-use line is a note for a Guard contract, not a different price. The innovator discount, its 25-shop cap, the `innovator` fee basis and the half-price self-host licence are gone; the registry stays for the badge and the vote.
- **The trap, closed.** Before, a missing self-host price meant a builder's shops were charged nothing. Now a counted builder business with no `licence.builder.fee` in the month's list makes `invoiceFor` throw `InvoiceRefused`, in plain words: the command fails with them, the route answers 409, and `invoice issue` (and the hourly auto-issue) issues nothing. It is never INR 0. A month with no counted builder business needs no licence price, so Operators' invoices still work for months priced by fleet's old tables. *(Those tables were removed on 11 Nov 2026; a month before the first list is refused before any invoice is worked out.)*
- **The recharge's payment fee** ([`ledger.ts`](../apps/fleet/src/ledger.ts)). `recharge.payment-fee` (236 basis points: Razorpay's 2% and its GST) comes off what is paid: credit = paid - ceil(paid x fee). Razorpay takes its fee as a share of what is paid, so this is exactly at cost, the order stays the round amount the Operator chose, and no gross-up rounds short. The credit is stored when the order is made, and the order's answer and the command say the fee and the credit before paying.
- **The AI cap** ([`aicap.ts`](../apps/fleet/src/aicap.ts)). A hosted shop's month-to-date model spend against `ai.cap` x (allowance + extra messages bought) / 1,000. At the cap, the heartbeat answer says `model: "off"` with the warning `ai_cap` until the month turns, and the Operator gets one `ai_cap` alert (a money rule: not a shop incident; it recovers on the 1st, or when extra messages bought lift the cap above the spend, and its words name both; a shop that then reaches the higher cap is alerted again, D87). Fleet decides because it alone holds the bought blocks; the bundle obeys as it does for `ai: "buttons"` (the agents repo's side). Builders' shops and own agents have no cap.
- **The ceiling** reads the plan prices of the list in force, so Basic's ceiling is INR 74.50.
- **The final stop's words.** At the final stop the open payment links are cancelled, the shop's own accounts and keys stay its own, the owner is told to write to hello@geometer.dev to be connected with another Operator, and the 90-day export is the builder's or Operator's only (`licence.ts` notices, `lease.ts`, the README).

Tests: the fleet suite went from 426 to 445: `aicap` (6), `prices-drift` (5, one of which skips without the agents checkout), `user-docs-prices` (3: the user page on plans and prices and the README's plan table say the list's numbers), and new tests in `invoice`, `ledger` (the payment fee) and `licence` (an unpaid licence holds back every shop of a client business); `invoice`, `own-agent`, `ledger`, `billing`, `plans-api`, `plans-cli`, `licence`, `licence-api`, `ceiling`, `summary`, `meter`, `costs-api` and `razorpay` follow the new lists. 443 pass and 2 skip (the Firestore emulator, and the drift check until the agents repo has `prices/`), in about 50 seconds under the machine's heavy-command limits. The agents repo's suites were not run here: that half is a separate change.

### Fleet: the builder licence at INR 199, and fleet's old price tables removed (11 November 2026)

The owner's decision of 10 November 2026 (plan decision 36; the addendum of 11 Nov in [ADR-0067](adr/0067-two-price-lists-one-source.md)). Nothing is deployed.

- **The price.** `apps/fleet/prices/list/2026-11-11.json` is the agents repo's new list, copied by `npm run prices:sync`. It changes only `licence.builder.fee`, from INR 149 to INR 199 per live client business a month; Operators' plans and every other rate are the 9 Nov list's. A month takes the newest list dated on or before its last day, so **November 2026 is the first month billed at INR 199**, all of it. No invoice had been issued for any month: no fleet is hosted (ADR-0055 and ADR-0059 add heartbeat fields inside `/v1/` because no older fleet exists), the Razorpay client has never been run against Razorpay, the repository holds no fleet database, and `collect.issue` only issues a month that is over.
- **No old format.** Fleet's own tables of 5 and 7 Nov (`geometer-fleet-prices/1`), their reader `loadPriceTable`, the old Gupshup id (`whatsapp.provider.gupshup.message`, in rupees), the cost lines' `table_is_newer_than_month` and the payment fee's fallback to 0 are gone; no month had been worked out or invoiced with them. Fleet reads only the lists in `prices/list/` and its cost files in `prices/costs/`. `costs/2026-11-09.json` still names the old tables in its `about`: a committed file is never edited, so it stays.
- **A month before the first list is refused** ([`prices.ts`](../apps/fleet/src/prices.ts) `NoPriceForMonth`). Before, a month older than every table was priced with the first one and the cost lines said so. Now a month that ended before 2026-11-09 has nothing to price it, and fleet says so in plain words wherever it is asked: `GET /v1/costs` and the invoice view answer 409, issuing answers 400 (not "Razorpay could not be asked"), `costs` and `invoice` exit 2, and auto-issue logs it and goes on. It is never priced with a later list and never INR 0.
- **A recharge needs the payment fee.** `ledgerTerms` treated a missing `recharge.payment-fee` as 0, for the old tables that had none. Every list sets it, so a list without it can now take no recharge (unknown, never zero).
- **The tests read the licence from the list.** The invoice, licence, own-agent and command tests take the builder licence from the list that prices November rather than writing 149 or 199; the meter's worked salon reads every rate from the list and the cost file. `user-docs-prices.test.ts` also checks the README's builder line.

Tests: **not run on this branch** (owner, 11 Nov: every branch is tested together once all features are built). The changed and new tests are in `meter`, `invoice`, `licence`, `licence-api`, `prices-drift`, `billing`, `aicap`, `own-agent`, `user-docs-prices`, `costs-api`, `plans-cli` and `plans-api`; the source files pass `node --check`.

## `geo-guard compile` and the Bookings upstream templates (3 November 2026, B14 and B19 Phase 1)

A client's Bookings agent calls four services (Razorpay, a WhatsApp provider, Google Calendar, a model API). Phase 1 of the implementation plan runs one Guard per service, each with that client's limits, and the deploy bundle builds them on the builder's server, where there is no Rust. Until now a policy bundle could only be built from an engine project's reviewed rules (`crates/geo-host/src/guard.rs`, `bundle`). `geo-guard compile --spec <spec.json> --out <bundle.json>` builds one from a small declarative file instead. The format is a contract with a generator outside this repository; it is written up in [guard-limits-spec.md](guard-limits-spec.md), the runtime-facing behaviour in [guard-for-pathways.md](guard-for-pathways.md), the decision in [ADR-0056](adr/0056-per-upstream-limits-spec.md).

**The compiler** (`adapters/boundaries/guard/src/compile.rs`, wired in `src/main.rs`). It reads the bytes twice: `geo_contracts::json::parse` first (refuses duplicate keys and trailing data, the same strictness Guard applies to a request body), then serde with `deny_unknown_fields` at every level (amounts are `String` fields, so a JSON number is refused by type). `validate` collects every problem, with the field path, before anything is built: ids, route templates (balanced `{name}`, no query, no `..`, no two routes that match one request equally well, read from the engine's own scoring in `classify`), operations named by rules, limits and intents that have no route, amounts (`valid_int_text` or `valid_dec_text`, at most six decimals because the engine counts in millionths), count caps (a whole number above zero: the engine reads any other count cap as 0), spend caps (above zero, fits an `i64` of millionths), the pairing of `at_most_once_effect` with an `intents` entry, and `fail_open` (refused). `build` makes each rule with `binding::version` (intent level `approved_rule`), advances it through the four activation steps with an accepted `Review` by `reviewed_by`, and calls the same `geo_rules::guard::build` the host calls; then it refuses a bundle whose `unsupported` list is not empty (Guard would otherwise leave the rule out and print a footnote) or whose ceiling is not `production`. The summary is `geo guard bundle`'s keys plus the spec's identity. The file is written to a temporary name and renamed. The provenance string carries the spec's name, version and reviewer but no hash of the file, so spacing in the spec cannot change the digest.

**Choices made from the engine's behaviour** (each read in `engine.rs` and then shown by `tests/compile.rs`):

- `approval_field` is always `"approval"` and is not in the spec. `handle_call` computes the call digest with `"approval"` hard-coded as the excluded argument, whatever the rule's `approval_field` is; `decide` looks an approval up by `(tenant, agent, call digest, policy digest)` when the request carries no such field (`usable_approval`), and `upstream_request` forwards the body unchanged. So the agent retries the identical call with no extra field, which matters because Razorpay may reject an unknown body field.
- An approval is used once; the identical call asked for again is held again under a new id, and once that is approved it is answered from the intent ledger (`Guard-Replayed: true`), because rules run before the ledger.
- A bundle with no rule has the ceiling `guard_shadow` and cannot run in enforce mode (`policy::may_enforce`, `Guard::new`). The WhatsApp, Calendar and model templates have no number worth bounding, so each carries an `argument_allowlist` rule that pins the call to the client's own phone number id, calendar id or model. The spec has that rule kind for this reason, beside the four the plan named.
- `at_most_once_effect` without an `intents` entry would be silently dropped from the bundle by `guard_binding`; the compiler refuses it.
- The Razorpay refund intent keys on `payment_id` and declares `X-Refund-Idempotency` with `derive_key` (Guard sends a key derived from the action: `geo-<32 hex>-<epoch>`, which fits Razorpay's documented format of letters, digits, hyphens and underscores, at least ten characters). `retry_safe` stays false because Razorpay does not document how long it keeps a key, so an uncertain refund is held for a person, never repeated.
- Guard matches path parameters after percent-decoding and forwards the path as the agent wrote it (`tests/compile.rs`, `the_path_a_parameter_decodes_to_is_forwarded_as_the_agent_wrote_it`). Guard checked a bundle's tenant but not its tool when this was first written (`a_guard_whose_tool_differs_from_the_specs_protects_nothing` pinned it); that is fixed, below. Both are recorded in Deferred D75.

**Fixes found on the way.** `coverage()` in `crates/geo-rules/src/guard.rs` had no arm for `forbidden_call`, so the summary listed it under "needs the provider" with an empty reason; it now says the call is refused before it is sent (`crates/geo-rules/tests/guard.rs`). The compose and Kubernetes examples set `state` to the directory `/var/lib/geo-guard`; SQLite cannot open a directory, and the runbook and the container test use `/var/lib/geo-guard/state.db`; `deploy_files.rs` replaces `state` with a file path, which is why it did not notice. `tools/release/Dockerfile.guard` had `ENTRYPOINT ["geo-guard", "run"]`, which makes `docker run IMAGE compile ...` run `geo-guard run compile ...` and, read from the manifests, makes the Kubernetes `ledger-writer` container start Guard's `run`; it is now `ENTRYPOINT ["geo-guard"]` with `CMD ["run"]`. A consequence: `docker run IMAGE --config x` no longer means `run --config x`; write `run` (the examples in this repository already do).

**Templates** (`deploy/pathways/bookings/{razorpay,whatsapp-cloud,google-calendar,model-openai,model-anthropic}/{spec.json,guard.toml}`). Each `guard.toml` is the production profile of `deploy/compose/guard.example.toml` with `mode = "enforce"`, `unlisted_tools = "deny"`, secrets as `${file:...}` (Google's `Authorization` is `${file:/run/google/authorization}`, which the token refresher rewrites before `POST /admin/reload`), a `bundle_digest` pin that is all zeros until the generator writes the real digest (so an unedited template does not start), Razorpay's owner declared as an approver with a `notify_secrets` file for the approvals relay (the production profile refuses an approver token in the file), and `listen = "0.0.0.0:8080"` with the admin port on loopback, for sidecars in the same network namespace.

**Tests.** `src/compile.rs` has 27 unit tests (the format, each refusal, determinism, the four reviews). `tests/compile.rs` has 15: a Guard compiled from the Razorpay template in front of a stub refuses a deposit above the maximum before sending, holds a refund above the threshold, lets the identical retry through once after an approval (by signed notification and by approver credential), never sends a second refund of one payment, refuses unlisted routes and payouts and a refund with no amount, holds the spend and count windows and resets them; a provider 500 on a refund is passed through unmarked and the identical repeat is held, never resent (an admin resolves it), while a 400 lets the repeat go with a new idempotency key; every template compiles, loads with its secrets in place, and starts an enforcing Guard that passes one call (adding the credential, not the agent's) and refuses another; the doc's example equals the template. The wire shapes in the Guard-for-pathways note were also captured from the real binary with the production-profile template.

**Guard checks its own protection (same day, later; ADR-0056 addendum).** Three changes in `adapters/boundaries/guard`, none of them in the bundle schema. *The tool check* (`src/selfcheck.rs`, `check_bundle_for` and `tool_mismatch`): a bundle whose rules, limits or intents name a tool other than `tool` in `guard.toml` is refused by `load_bundle_bytes` (start, rollout, rollback), by `Guard::new` for the store's active policy (it can win over the file), by `reload` (the file's tool against the policy in force: nothing is applied) and by `verify-bundle`; the match over `RuleBody` names every variant, so a new rule family must say whether it carries a tool. *Tripwires* (same file): from the loaded bundle, one call per per-call rule that must not be allowed (maximum plus one unit, minimum minus one unit in the bound's own decimal places, threshold plus one unit expecting a hold, a value no allowlist suffix ends, a value outside an exact list, any call to a forbidden route), built as a request on the rule's own route, resolved by `classify` (now reached through `resolve_route`), evaluated with the Guard's own tool by the built-in rule evaluator and folded by `fold_evals`, the function `decide` now shares. The target rule's verdict must be the expected one and the whole call must not come out allowed; no route, a route that resolves to another operation, the at-most-once rule and every limit are "not self-testable" and counted as that. Nothing is dispatched, saved, reserved or recorded; a failure sets `Guard.selfcheck`, which `/readyz` (`self_check_failed`), `handle_call` (enforcing only: 503 `guard_unavailable` with `reason_code: "self_check_failed"`) and `GET /admin/status` (`tripwires`) read, and one stderr line per failed rule says which rule expected what. It runs at the end of `Guard::new`, after `reload`, after a rollout or rollback, and from a thread every `tripwire_interval_s` (300; `config.rs`, a live setting). `geo-guard verify-bundle [file] --config guard.toml` (`main.rs`) runs the same pure `selfcheck::run` offline, reading only six settings from the file; `compile` runs it on its own output and prints it as `tripwires`. *Limits and exact pins:* a limit refusal (`engine.rs`, `limit_refusal`) now says the real count or amount and carries `guard.reason_code: "limit_exceeded"` and a `detail` (the stores' `AdmitError::LimitExceeded` gained `requested`); `guard.code` and `retry` are unchanged for old clients. `"match": "exact"` on `argument_allowlist` compiles to a `forbidden_call` with `unless` conditions (`compile.rs`, `rule_body`), and the four non-Razorpay templates use it; the Razorpay template's `approval_ttl_seconds` is 21600. A call is also never decided under a policy the tripwires have not seen: `handle_call` compares the digest of the policy it read with the one the last run covered and runs them again when they differ (a shared store can change without a trigger of this process), and a run holds `selfcheck_run` from the read of the policy to the write of its answer, so an older answer cannot land over a newer one. Tests: `tests/selfcheck.rs` (the start-up refusal from the real binary, the store-wins case, rollout, offline verify, each rule kind's tripwire, the mismatch failing every tripwire, not-ready and refusing then recovered by a rollout, a watching Guard, nothing dispatched or stored, the periodic run), `tests/compile.rs` (the old characterization test now asserts the refusal; the same mismatch forced into the store is caught; limit and TTL shapes; exact pins), `tests/limits.rs`, `tests/reload.rs`.

**Limits.** Written in Deferred D75. No qualification case was run for this change and `qualification/status.toml` is unchanged; nothing was run against Razorpay, WhatsApp, Google or a model API.

**The image, rebuilt with the self-check (same day, later).** `tools/release/build-linux.sh --candidate 0.1.0-alpha.2-pathways.1 --arch aarch64 --no-notices --release-names --out DIR` (58 minutes on the throttled Mac; `apps/web/dist` was copied from the main tree's ignored build output and removed afterwards) and then `tools/release/build-guard-image.sh --binary ... --version 0.1.0-alpha.2-pathways.1 --platform arm64` gave `geo-guard:0.1.0-alpha.2-pathways.1` (image id `aacecfc18807`, 12,975,850 bytes, from commit `ca8fc68e`; the two earlier images are kept). In it: `compile` on the Razorpay template wrote a bundle byte-identical to the macOS build's (digest `sha256:369678412516...`, tripwires 4 of 4, 4 not self-testable); `verify-bundle --config` accepts it; a refused spec exits 1 and writes nothing; `run` with a `guard.toml` whose `tool` is `whatsapp` (production profile, secrets mounted, read-only root, uid 65532) exits 1 with the single `cannot start: the policy bundle names tool "razorpay" ...` line and nothing on stdout, while the right tool prints `geo-guard ready` and stops with exit 0 on `docker stop`. The real-container test (`GEO_GUARD_LINUX_BIN=... cargo test -p geo-guard --test container -- --ignored`) passes against the new binary (held call, kill, restart, stop in 1.3 s). The Linux target directory (1.2 GB), the tarball and the web copy were removed.

**The image.** `tools/release/build-linux.sh --candidate 0.1.0-alpha.2-pathways --arch aarch64 --no-notices --release-names` (41 minutes on a throttled Mac; it needs `apps/web/dist`, which was copied from the main tree's ignored build output) and then `tools/release/build-guard-image.sh --binary ... --platform arm64` gave `geo-guard:0.1.0-alpha.2-pathways` (12.8 MB, from commit `57621ef1`). In it, `docker run --rm --user "$(id -u):$(id -g)" -v DIR:/work IMAGE compile --spec /work/spec.json --out /work/bundle.json` on the Razorpay template wrote a bundle byte-identical to the one the macOS build writes (digest `sha256:faa244bd192e...`), `verify-bundle` in the image accepts it, and a refused spec exits 1 and writes nothing. The existing real-container test (`GEO_GUARD_LINUX_BIN=... cargo test -p geo-guard --test container -- --ignored`) passes with the new entrypoint: Guard starts from the default command, holds a call, survives a kill and stops in 1.3 s.
**The daily summary** (ADR-0055 addendum 1, 3 November 2026). The owner asked for a summary per shop per day, kept 13 months, for three things: the shop's monthly report, billing (a fee per live shop per month) and the owner's own numbers. Schema 2 adds a `daily` table, one row per day, deployment and client agent, clustered by day; the day is the calendar day in the configured `timezone` (so it ends at 18:30 UTC for Asia/Kolkata). `recordHeartbeat` upserts it in the same transaction as the heartbeat, so there is no nightly job and a restart loses nothing. The row holds counts only: minutes heard, up and ready, guarded, enforcing and live, steps and errors summed from `since_last`, the most pending and failed seen, incidents opened, and the pathway, version and bookings as of the day's last heartbeat. Nothing new is accepted from the sender.

*Minutes, not heartbeats.* A row remembers the last UTC minute it counted (the minute the service received the heartbeat, never `sent_at`) and counts a minute only if it is later; SQLite evaluates every right-hand side of the upsert against the old row, so that one statement does it. Two heartbeats in a minute add one minute, the first deciding its flags; their steps and errors both add. One exception is written down because it goes beyond "a minute with a heartbeat": a sender on a 60 s cadence jumps a clock minute now and then by a fraction of a second, which would cost a healthy server 0.1% to 0.3% of its minutes, so a heartbeat 90 s or less after the shop's previous one also counts the one minute between them, as what both neighbours said. A missed send (120 s) is not bridged. [`daily.ts`](../apps/fleet/src/daily.ts) holds the rules (`minuteFlags`, `BRIDGE_MS`, the live-day sentence `liveDayRule`, `uptimePercent`, `monthReport`); [`days.ts`](../apps/fleet/src/days.ts) turns a moment into a day in a zone and back (a day can be 23 or 25 hours where clocks change).

*The live-day rule* is a sentence in `daily.ts` that the README quotes and a test checks: a shop is live on a day when it had at least `live_day_min_minutes` (60) minutes that day with the runtime up and ready and every Guard in enforce mode (a shop with no Guard is never live). The two conditions must hold in the same minute, so `minutes_live` is a column of its own. The rule is applied when a day is read, so changing the minimum re-judges stored days.

*Incidents* are counted by the alert engine when one opens ([`alerts.ts`](../apps/fleet/src/alerts.ts)): on the day it was first seen, for its client agent, or for every agent of the deployment for a quiet server. *Retention* is the current month and the `daily_retention_months` (13) whole months before it, cut at local midnight on the 1st by the existing hourly prune (`pruneDaily`; what `prune()` returns is unchanged). `agent forget` keeps the days. *Reading it:* `GET /v1/daily` and `GET /v1/months` ([`server.ts`](../apps/fleet/src/server.ts)) and the `daily` and `month` commands ([`cli.ts`](../apps/fleet/src/cli.ts)); the month report gives each shop's days live, uptime (up minutes over the whole clock minutes from its first heartbeat or the month's start to the month's end or the current minute, rounded down), steps, errors, incidents and pathway version, and the totals. Measured: 166 bytes a row, about 61 MB for 1,000 shops for a year; a month report for 1,000 shops about 150 ms. Tests: [`days.test.ts`](../apps/fleet/test/days.test.ts), [`daily.test.ts`](../apps/fleet/test/daily.test.ts) (minutes, the midnight boundary, a quiet server, shadow against enforce, the jumped minute, the version 1 upgrade), [`daily-engine.test.ts`](../apps/fleet/test/daily-engine.test.ts) (incidents, retention, config), [`daily-month.test.ts`](../apps/fleet/test/daily-month.test.ts) (October worked out by hand, in [`month-example.ts`](../apps/fleet/test/month-example.ts)), [`daily-api.test.ts`](../apps/fleet/test/daily-api.test.ts), [`daily-cli.test.ts`](../apps/fleet/test/daily-cli.test.ts), [`daily-service.test.ts`](../apps/fleet/test/daily-service.test.ts) (the whole service from a config: the zone and the minimum are wired, and the days survive a restart) and [`daily-docs.test.ts`](../apps/fleet/test/daily-docs.test.ts).

**Limits.** See [Deferred D100](Deferred.md#d100--fleet-service-appsfleet-what-it-does-not-do-3-november-2026). The alert texts are English only. 174 tests run in about a second.

## Clean-up of 3 November 2026: dead code, the old-market packs and the unused screenshots (ADR-0057, owner's rule "remove old redundant code as you add new")

Six commits on `cleanup-retire`, driven by the redundancy audit of the same day and re-checked against the tree at `9286b513`: the dead code, the packs, the Razorpay note, the docs, one commit for what the dead-code removal left unused (`situations::column_plain`, the `ProblemInfo` import in `trust.rs`, the `serde_json` import in `current_model.rs`) and one separate commit for a clippy lint in `jobs.rs` (`n % 6 == 0`, `manual_is_multiple_of`) that already failed at `9286b513` and blocked the clippy check; that last commit can be dropped if the lint is fixed elsewhere.

- **Unreferenced functions.** `git grep -w` over every tracked file found no caller for 19 `pub fn`s. Eighteen were deleted:
  `tls::TlsStream::peer_ip`, Guard's `Server::is_draining`, `transport::Client::uses_h2`, `Upstream::is_tls`,
  `assessment::verification_digest` (`renew` computes the same digest inline), `intent::arguments_digest`,
  `Collector::wait_control`, `Runtime::projection_text`, `Runtime::http_batch`, `Keys::suite_of`, `Keys::head_hash`,
  `geo_gateway_embed::docker_arch`, `current_model::detected_json`, `explore::load_tasks`, `infer::confidence_counts`,
  `Sandbox::pulled_image`, `situations::column_name` and `workload::load_config`; the doc comments that linked to
  `load_tasks` and `load_config` now say what the remaining function does. The two-line `_problem_type_is_used` stub in
  `trust.rs` went too. **Kept: `geo-evidence` `vault.rs` `rewrap`** (no caller, but it is the only way to
  move a tenant's data keys under a new key-encryption key ("after a new one is made, or keys move between stores"), which
  is the missing half of key-encryption-key rotation in R16 evidence custody (ADR-0037); the owner decides whether
  to build the command that calls it or to drop it). `decode_decision` (mirrors the generated Python function) and `default_specs` (goes with the
  autonomy backend) were never candidates.
- **`tools/perf/bench.py`** (105 lines, a manual timing harness that no case or script ran) and the 48 workspace
  screenshots in `docs/design/screens/` (5.0 MB; no document, case, script or test read them; `docs/design/desktop.md`
  section 9 says where they went). The measurement of record for Explore speed is `R13-explore-performance`.
- **The commerce and CRM/ERP packs** (ADR-0053 slice M4), described in the section above: Shopify, Zendesk, Intercom,
  Salesforce, HubSpot, NetSuite. Removed with their generators and the tests that only ran them (741 Rust lines, 534 Python
  lines, 3,182 lines of JSON data). **Kept:** the pack engine (`geo mcp try`, `twin`, `record` and `wrap` call it), the
  payments pack with Stripe and Adyen (the kept MCP tests use an Adyen-shaped server) and the dialect mechanisms. User
  docs (`alpha-limits`, `check-your-agent`, `mcp-wrap`, `troubleshooting`, `works-with`) and the `--pack` help text no
  longer name the retired providers.
- **Not removed, on purpose.** The R11/R12 corpus harness (a proposed patch, [Deferred D76](Deferred.md#d76--the-r11r12-corpus-harness-is-not-retired-yet-no-recorded-way-to-retire-a-required-case-3-november-2026)),
  and everything in the audit's group 3 (`apps/web`, `apps/desktop`, the workspace server and views, `geo open`/`geo status`,
  certificate links): they go when the open panel ships.
- **Razorpay.** `deploy/pathways/bookings/README.md` says the `razorpay/` files are fixtures generated from the agents
  generator (`razorpayLimitsSpec`); the other four upstream specs are still maintained by hand here. The files did not move.
- **Requalification.** Nothing was requalified. Every deletion changes inputs of required cases; the list is in the work report
  of this change and the one whole-tree requalification at the end of the phase covers it.
## The Guard image published to GHCR: `ghcr.io/geometerlabs/geo-guard:pathways-preview.1` (3 and 4 November 2026)

The owner said yes to publishing the Guard image and no to any app release, so nothing else moved: no GitHub release, no `geometer-releases` commit, no website, no `geo` image, no npm package. The binaries are `build-linux.sh --candidate pathways-preview.1 --release-names` from commit `007d5b4297b2` (main at `9286b513` plus the `notices.sh` wording fix below), once per architecture so each run held the heavy-command lock for one build and not two (x86_64 about 48 minutes, aarch64 about an hour on the throttled Mac; the second run took `--share` so the notices were written once). `apps/web/dist` and `apps/web/node_modules` were copied from the main tree's ignored output for the run and removed afterwards, as were the 2.2 GB Linux target directory and the tarballs.

**What is in the image now.** `Dockerfile.guard` and `build-guard-image.sh` add, root-owned and read-only under `/usr/share/doc/geo-guard/`: `THIRD_PARTY_NOTICES.txt` (272 KB) and the four `sbom-*.cdx.json` files (the tarball's `share/`), `TERMS.md` (from `geometer-releases`, passed with the required `--terms`; not copied into this repository) and `NOTICE` ([`tools/release/guard-image-NOTICE`](../tools/release/guard-image-NOTICE): closed binary, covered by `TERMS.md`; open-source components keep their licences; the verifier is Apache-2.0). The build refuses to run without the terms or without a non-empty `THIRD_PARTY_NOTICES.txt` (`--no-notices` makes a development image and says not to push it). Labels: title, version, `source`, `licenses=LicenseRef-Geometer-Alpha-Terms`, `dev.geometer.notices`, and the description "Geometer Guard, preview for the pathways deploy bundle. Not yet qualified for production traffic." (an `ARG` in the Dockerfile, to stay until the fail-closed minimum, plan B14, passes). Still distroless `static` nonroot, no shell, uid 65532; 15.95 MB (amd64) and 14.13 MB (arm64) against about 13 MB before.

**Two licence statements fixed on the way.** `notices.sh` began `THIRD_PARTY_NOTICES.txt` with "Geometer itself is Apache-2.0", which contradicts `TERMS.md` (the programs are closed; only `geometer-verify` is Apache-2.0). It now says the programs are covered by the alpha terms and the verifier is Apache-2.0. Its section heading also named the checkout folder ("Rust dependencies of guard-image"); it now names the workspace. Not fixed, and for the owner: the workspace `Cargo.toml` has `license = "Apache-2.0"`, so the CycloneDX SBOMs describe Geometer's own crates as Apache-2.0 (and the notices of any release built before this change carry the old sentence). `NOTICE` says the terms in `TERMS.md` govern the program whatever an SBOM field says; see Deferred D75.

**Smoke tests, before anything was pushed, on each image** (kept as [`tools/release/guard-image-smoke.sh`](../tools/release/guard-image-smoke.sh)). On a copy of the Razorpay template: `compile` exit 0, bundle digest `sha256:369678412516...` on both platforms and equal to the earlier macOS and arm64 builds; `verify-bundle --config` (with that digest written into the copy) exit 0, "tripwires: passed 4 of 4, not self-testable 4"; `run` with `tool = "whatsapp"` (production profile, secrets mounted, read-only root, tmpfs state, uid 65532) exit 1, stdout empty, the single `cannot start: the policy bundle names tool "razorpay" (rule deposit-amount and 7 more) but guard.toml says tool = "whatsapp": ...` line, and `verify-bundle` refuses the same pair; the right tool prints `geo-guard ready mode=enforce ...` and `docker stop` exits 0; the notices, terms, NOTICE and SBOMs are in the image and there is no shell. amd64 ran under emulation.

**Pushing, and a surprise.** The two platform tags were pushed (`pathways-preview.1-amd64`, `-arm64`) and `docker buildx imagetools create --annotation index:...` was run as in runbook 9.2. It wrote a Docker manifest list and dropped the annotations without a word, because the Docker image store builds Docker-format images; the public `geo` index has none either (read with the registry API). GHCR shows a multi-platform package's description from the index annotation, and the description had to be the honest one, so [`tools/release/ghcr_index.py`](../tools/release/ghcr_index.py) now rewrites each platform manifest to OCI media types (same config and layer blobs, so the image ids are the tested ones: `sha256:d31f3a8dbf6d...` amd64, `sha256:671ff17d6cde...` arm64), tags it under its platform tag again, and writes an OCI index with the four annotations under `pathways-preview.1` and `pathways-preview`. The package was private while this happened. Published digests: index `sha256:6d297c9fe7b62473078788bbc843ae83c6a21c75bfe7139a9801ddfcacf9929c` (the one builders pin), amd64 manifest `sha256:a6de1cfa5f27dbd86047e9af88ab6af7cba2d4c6c4dc8664c94ae08c707a074b`, arm64 manifest `sha256:31e063618416241f2aefc3c81a9d4eae1197a6f596f37108d33168c08f9907a2`. The first push's Docker-format manifests (arm64 `sha256:451cab7e5f4a...`, amd64 `sha256:f0dd3da72afb...`, list `sha256:254208462d83...`) are left as untagged versions of the package with the same blobs; nobody should pin them.

**Checked after the push.** `imagetools inspect` shows an OCI index with `linux/amd64` and `linux/arm64` and the annotations. Pulled from the registry by the index digest (signed in, the package being private; Docker keeps one platform per digest reference, so the arm64 pull came after removing the amd64 one), each platform's image has the tested image id and passed the same smoke test again, amd64 under emulation and arm64 natively. The package is linked to `GeometerLabs/geometer` already (the image's `source` label did it); its visibility is still private, and the REST API documents no call to change that, so it needs the owner's click (runbook 9.2a). Anonymous pulls are refused (token 401) until then.

**Limits.** See [Deferred D75](Deferred.md#d75--geo-guard-compile-and-the-bookings-upstream-templates-what-they-do-not-do-3-november-2026): the image is unsigned and not qualified for production traffic.

## The Guard image `ghcr.io/geometerlabs/geo-guard:pathways-preview.2`, built after the licence-field fix (4 November 2026)

`pathways-preview.1` was built while the workspace `Cargo.toml` said `license = "Apache-2.0"`, so its SBOMs call Geometer's closed crates Apache-2.0. Commit `f2f0e626` fixed the field (closed crates `LicenseRef-Geometer-Alpha-Terms`; `geo-contracts`, `geo-verify`, `contractgen` Apache-2.0; `cargo deny` and `cargo about` skip Geometer's own crates; the image `NOTICE` says so), and `preview.2` is the image built from it, the one the owner will make public. The owner approved publishing it on 4 November; as with `.1`, nothing else moved (no release, no website, no `geo` image, no npm package), and the package stayed private.

**Checked before the long builds.** `notices.sh` was run alone first (4 minutes) and then both architecture builds took `--share` of its folder, so a wrong licence would have cost minutes, not two hours. `cargo about` 0.9.2 accepted `private = { ignore = true }` in `about.toml` as written (no config change was needed), `cargo deny check licenses` passed, and `THIRD_PARTY_NOTICES.txt` (271,873 bytes) names none of Geometer's crates as third-party. The SBOMs, counted by the new [`tools/release/sbom-own-licences.py`](../tools/release/sbom-own-licences.py) (path-source packages plus each SBOM's root; the build targets cargo-cyclonedx lists under a package are not packages), on the notices folder and again on the files inside each platform's image: `sbom-geo-cli` 18 Geometer crates (16 `LicenseRef-Geometer-Alpha-Terms`, 2 Apache-2.0), `sbom-geo-guard` 7 (5 and 2), `sbom-geo-verify` 2 (0 and 2: `geo-contracts` and `geo-verify`). `sbom-web` has no Rust crate; its root component `geometer-web` (an npm package, `apps/web/package.json` has no `license`) states no licence at all, which is not wrong but not tidy either (Deferred D75 item 9). The image `NOTICE`, `THIRD_PARTY_NOTICES.txt` and `TERMS.md` were byte-identical to their sources in both images.

**Build.** Binaries from commit `f2f0e62608a0` (main, no local changes) as candidate `pathways-preview.2`, once per architecture through the heavy-command lock: x86_64 about 43 minutes, aarch64 about 37 (preview.1 took 48 minutes and an hour, with the notices written in the same run). Images 15.95 MB (amd64) and 14.12 MB (arm64). The Razorpay bundle digest is `sha256:369678412516...`, the same as in `.1` and the earlier builds. Smoke test (`guard-image-smoke.sh`) passed every check on both platforms before the push, and again on each platform pulled back from the registry by the index digest (the local tag removed first so the pull is a real download; the image id was the tested one each time; amd64 under emulation).

**Published.** Index `sha256:64a12ed0cb538fac1e6b2e0d178bf8f70673822c4c1f3af6bb34f06242b6ac90` (OCI, annotations: source `https://github.com/GeometerLabs/geometer`, the "preview ... Not yet qualified for production traffic." description, version `pathways-preview.2`, licenses `LicenseRef-Geometer-Alpha-Terms`), under the tags `pathways-preview.2` and `pathways-preview` (the floating tag moved from the `.1` index to this one). Platform manifests: amd64 `sha256:d2a6786903a1f0a77db0bd0b3795ed8735633441ba9ebc2f17b149af927bdcb1` (image id `sha256:343c2a1c8727...`, tag `-amd64`), arm64 `sha256:f202cda8da471c83a6ce0d6345ce6a31f466aea2fdb9384198fece5921a0d14f` (image id `sha256:73ed12b3d8e5...`, tag `-arm64`). As in `.1`, `docker push` left the two Docker-format manifests (amd64 `sha256:6d262b68c18f...`, arm64 `sha256:9e39472f65ba...`) as untagged versions of the package; nobody should pin them. `pathways-preview.1` and its platform tags are untouched (index still `sha256:6d297c9fe7b6...`) and superseded, but they live in the same package, and **GHCR visibility belongs to the package, not to a version (the versions API has no such field): making the package public publishes every version, `.1` and the five untagged Docker-format manifests included, unless the owner deletes the ones that should not be public first.** The package is still private and linked to `GeometerLabs/geometer`; the owner's click makes it public (runbook 9.2a). GHCR was signed in with `gh auth token` for the pushes and logged out afterwards (`docker logout ghcr.io`; the keychain holds no ghcr.io entry).

**Made public (4 November 2026).** The owner deleted `pathways-preview.1`, its `-amd64` and `-arm64` tags and the three untagged manifests from its push in the GitHub UI (GitHub calls these deletes permanent), then made the package public. Five versions remain, all `.2`: the index, its two platform manifests and the two untagged Docker-format copies. Checked with no credentials: the anonymous token endpoint answers 200; `pathways-preview.2` and `pathways-preview` resolve to `sha256:64a12ed0cb53...` with the four annotations; `pathways-preview.1` answers 404; every blob of both platform manifests (config and 16 layers each) downloads and hashes to its digest.

**Also noticed.** The CycloneDX `bom-ref` values record the checkout the SBOMs were generated in (`/Users/navaltharun/Work/geometer/monorepo/.claude/worktrees/guard-image-2/...`), as in `.1`; the binaries do not carry it (built with `--remap-path-prefix`; checked: no `/Users/` string in either platform's `geo-guard`), the SBOMs do (Deferred D75 item 9).

**Limits.** See [Deferred D75](Deferred.md#d75--geo-guard-compile-and-the-bookings-upstream-templates-what-they-do-not-do-3-november-2026): the image is unsigned and not qualified for production traffic.


## Geometer's own infrastructure: Terraform on Google Cloud (8 November 2026; written and checked, never applied)

Plan section 6 asked for Geometer's own servers as Terraform in fairstake's layout. It is in [`deploy/infrastructure`](../deploy/infrastructure/README.md), beside the Compose, Kubernetes and systemd files, because it is the same kind of thing (how Geometer's software is run). **Nothing was planned against the real project, applied, enabled or created; billing is not linked.** What is left, and what is unsure, is [Deferred D79](Deferred.md#d79--geometers-own-google-cloud-terraform-what-it-does-not-do-8-november-2026).

**Shape.** `environments/prod` with ten modules (`network`, `partner_server`, `fleet_server`, `backups`, `secrets`, `registry`, `github_wif`, `monitoring`, `logging`, `firebase`), a GCS state bucket named `geometerlabs-prod-terraform-state`, bootstrap scripts (enable APIs, make the state bucket; marked not run), a README with the owner's 18 steps from billing to DNS, a fresh-rebuild runbook, a names-only secrets inventory and a per-resource cost table. Fairstake was read for layout and style only; no GKE, Cloud SQL or Pub/Sub.

**Decisions made while writing it.**
- **One project, `geometerlabs-prod`.** It holds the Firebase project that exists, and fleet reaches Firestore with its VM's service account, so a second project would add cross-project grants for nothing. Read with a data source (with a check of the project number), never a `google_project` resource. The Firebase project and the Firestore database are adopted with `import` blocks in the root module, with `prevent_destroy`, `deletion_policy = "ABANDON"` and the live settings (asia-south1, native, delete protection on, point-in-time recovery off), so a plan cannot recreate them. Firestore rules are not managed here; public-web releases them.
- **No default network.** A private network with two subnets (Mumbai, us-central1), 443 in from anywhere and port 22 only from Google's IAP range, so none of Google's default open-SSH rules exist. Both VMs use OS Login, shielded VM settings and static IPs.
- **Fleet on its own always-free e2-micro in us-central1**, standard disks totalling 30 GB. Its service account has `roles/datastore.user` and the VM has the `cloud-platform` scope, both, as ADR-0058 requires (the metadata-server token is limited by scopes as well as roles). Fleet's config is rendered by Terraform from non-secret settings and stored as instance metadata; secrets are copied from Secret Manager into files on each boot, with the VM's own token (no key file), and mounted read-only. Caddy is in the same Compose file.
- **The Operator server is prepared, not set up.** The startup script (idempotent, every boot) installs Docker from Docker's apt repository, Node 26 (hash-checked), the bundle at a pinned commit, the Guard image by digest, mounts the data disk and copies the server-level secrets into a folder. `geometer init` and the shops are the owner's, over IAP SSH, because `init` writes the age secret key, which must leave the server.
- **Secrets are containers only.** No secret version, service-account key or HMAC key is created by Terraform, so none can reach its state.
- **Backups: two buckets** (one since 9 November 2026: the bundle dropped Litestream; see "Fleet and its Terraform after the owner's decisions of 9 November 2026"), because the bundle asks for two places. The stream bucket has no age-based delete (an idle shop's newest Litestream snapshot may be months old); the snapshots bucket has a 45-day backstop over the bundle's 30. Write-only is exact only for snapshots; Litestream needs list and delete on its own bucket (D79).
- **Deploys:** the WIF module is fairstake's, with a tag-only condition. A tagged run of the repository builds the fleet image, pushes it to Artifact Registry and runs `/opt/fleet/deploy.sh` on the VM over an IAP tunnel as an OS Login administrator of that one instance. `deploy.sh` refuses images outside our registry and goes back to the previous image if `/healthz` fails. The workflow is kept in `ci/` and is not active until the owner applies the Terraform.
- **Watching the watcher:** one uptime check on `https://fleet.geometer.dev/healthz` and two alert policies (down five minutes; certificate within 14 days), email only to a `@geometer.dev` address (a variable validation refuses any other). It is off by default (`enable_uptime_check`) so it does not fire before DNS and the first deploy.
- **Logging module, small:** two alert policies on Admin Activity logs (access rules or firewall rules changed). No BigQuery sink (money, no use here).

**Cost, and a warning.** Per-resource table with sources in [costs](../deploy/infrastructure/docs/costs.md). At the lower of two disagreeing e2-medium prices the total is about INR 4,120 a month (INR 4,860 with 18% GST) against the INR 5,000 cap, which must also pay for the model API and the WhatsApp sandbox; at the higher price it is about INR 6,460. The plan's INR 2,000-2,500 for the server did not include two IPv4 charges (INR 686) or the data disk. Levers are listed there (e2-small, a one-year commitment, starting the Operator server later).

**Checks run** (Terraform 1.16.4, no `plan`): `terraform fmt -check -recursive` clean; `terraform init -backend=false` and `terraform validate` valid in `environments/prod` and in each of the ten modules; the two startup scripts and the Compose file were rendered with `templatefile` and the scripts passed `bash -n`; the compose file parses as YAML; the two bootstrap scripts passed `bash -n`. No cloud API was called.
## Guard where it differed from its docs, and approval by several named people (8 November 2026, ADR-0060 and ADR-0061)

Three changes in `adapters/boundaries/guard`, one shared function in `crates/geo-rules`, and four optional contract
fields. The companies kit (B58) found the first two on 5 November; the third is B37. Guard's side only: the agents
repository was not edited, and what it needs is in Deferred D81 and D82.

**A bounded number, read the way the provider would** (ADR-0060). `geo_rules::calls::decide_call` read text that spells a
number (`"500"`, and `"+500"` through `i128::parse`) as that number. That is right for Explore, which judges what a recorded
call means, but Guard forwards the text, and the provider's reading of it is the provider's business.

- **The check.** `calls::wire_number_problem` runs before `decide_call` in Guard's rule evaluator, so the tripwires use
  it too. A bound with no `encoding` takes only a JSON number. One with `encoding = "string"` takes only text that spells
  the number canonically. Where both bounds are whole, a fraction is refused (`500.5`, and `500.0`). Each refusal names
  the rule and says why ("amount is text ("20000"), not a JSON number: ...").
- **Where it lives.** `encoding` is an optional field of `RuleBody::ArgumentBound` (core.toml, the generated Rust,
  TypeScript and Python), written only when set, so every existing digest stays. Explore and `mcp_try` keep it and ignore
  it.
- **The spec.** It takes `"encoding": "number" | "string"`. `number` is written as absent. The compiler refuses a
  number-encoded bound on a path parameter, or on an operation reached only by `GET`, where every value is text.
- **The tripwires.** Each bound gets one more: its own edge value written the other way. For a number bound that is the
  maximum as text (`"200000"`); for a string bound, the edge with a `+`. A string bound's out-of-range tripwires are
  written as text too, so a type refusal cannot hide a broken range. The Razorpay template's tripwires go from 6 to 8;
  `tools/release/guard-image-smoke.sh` and the doc samples say so.
- **What stays as it was.** `call_bound_approval` and spend limits still read numeric text: a hold is never a pass.
- **Tests changed.** `tests/same_rule.rs` now declares `"string"` on the bound it drives with the test world's text money
  (`"5.00"`), and a new test shows the one asymmetry with Explore. `tests/selfcheck.rs` counts one tripwire more per bound;
  its GET query-string bound declares `"string"`.

**A settled repeat says it is done** (ADR-0060). After `POST /admin/intents/resolve` with `happened`, the identical call
was a 409 that looked like "the same action with other arguments". When the provider's reply had been a 5xx, the store
had kept that reply (`response = COALESCE(new, old)`), and Guard *replayed the 500* with `Guard-Replayed: true`.

- **Replays.** Only a 2xx reply the provider sent is replayed now (`plan_intent`).
- **Otherwise** the answer is `IntentPlan::AlreadyDone`: a 409 `conflict` with `reason_code: "already_done"` and a
  `detail` holding the intent, its state, `confirmed_by` and the recorded provider status.
- **The record.** `resolve` records `confirmed_by = "operator:<admin id>"` and `effect = committed` on a `happened`
  intent, and a `control:intent_resolved` evidence entry for either resolution.
- **The docs.** The pathways doc promised "the recorded outcome", which does not exist; it is corrected.
- **Tests.** `tests/compile.rs`, `a_refund_a_person_settled_as_happened_is_never_sent_again_and_its_500_is_not_replayed`.
  `tests/recovery.rs` already asserted the 409, and still does.

**Approval by several named people** (ADR-0061, B37).

- **Roles.** A role says how many different holders must approve (`approvals_needed`: `guard.toml`, `POST /admin/roles`,
  1 to 20, 1 stored as absent). Amount tiers stay role ceilings, so "two of the committee above 100.00" is two roles.
- **The request.** A request keeps its role's number. Each answer is an `ApprovalVote`, and `store::apply_vote` is
  applied in one transaction (SQLite immediate, Postgres `FOR UPDATE`). Enough different approvals approve it; any one
  deny denies it; a person answers once, and a second answer is a 409 "is already approved by asha".
- **Requesters.** The agent names them in `Geo-Requested-By`; it is stripped before forwarding and is not part of the
  call. They are recorded on the hold (others asking for the identical call join it) and may not decide it.
- **At use.** Every approving voter is checked again: in the directory, not removed, still covered, not a requester,
  and enough of them (`store::recheck`, shared by both stores).
- **Reviews.** `/admin/reviews` adds `approvals_needed`, `approvals_given`, `votes`, `requested_by` and
  `may_still_decide` to these requests only.
- **Evidence.** Each vote is a `control:approval_vote` entry.
- **Storage.** SQLite schema 7 and Postgres migration 5 add three columns. Postgres stays add only, with the same oldest
  writer.
- **Single-owner approval is unchanged.** The new contract fields are absent, `decide` is the same store call, and the
  approval and review JSON have the same keys. The only edits to existing tests are the new field in two `RoleDecl`
  literals (`tests/harness/mod.rs`, `tests/review.rs`).
- **Tests.** Three new tests in `tests/approvals.rs`:
  - two of three approve, one answer alone does not, and the same person twice is not two;
  - one deny refuses, and nobody who asked decides (including someone who joins by asking for the identical call);
  - every approving voter is checked again at use, a role that needs more people than it has is reported, and 0 is
    refused.

  `tests/compile.rs` checks that `Geo-Requested-By` never reaches the provider.

**Limits.** Deferred [D81](Deferred.md#d81--guard-reads-a-bounded-number-as-the-provider-would-a-settled-repeat-says-it-is-done-what-is-left-8-november-2026)
and [D82](Deferred.md#d82--approval-by-several-named-people-b37-the-relays-contract-and-what-guard-does-not-do-8-november-2026)
(the relay's contract). No qualification case was run, and `qualification/status.toml` is unchanged.

## Fleet's own database backup and WhatsApp alerts (8 November 2026, ADR-0063)

Two gaps in the new Terraform's fleet service ([ADR-0063](adr/0063-fleet-own-backup-and-whatsapp-alerts.md), [D84](Deferred.md)). Built and tested against fakes on this machine; nothing was run against Google or Meta, and no `plan` was made.

**The backup** (`apps/fleet/src/backup/`). Every night, from `backup.at_utc_hour` (21 UTC, 02:30 in India), `backup.ts` makes SQLite's online backup of the live file, checks it, counts rows per table, gzips and age-encrypts it to every key in `backup.recipients`, and puts `fleet/<stamp>/fleet.db.gz.age` and `fleet/<stamp>/manifest.json` in the bucket (`gcs.ts`: a plain JSON-API client, the VM's metadata token from `firestore.ts`, "only if it does not exist", no delete). A failed night is tried again each hour. Every 7 days `drillNow` restores the newest copy: hash against the manifest, decrypt, open read-only, `integrity_check`, schema version and row counts against the manifest. `alerts.ts` turns four conditions into fleet's own notices (not incidents; why is in ADR-0063). The commands are `backup key new|now|drill|status|restore` (restore writes a new file and refuses the live one). `age.ts` is the bundle's, now with several recipients (`provenance/ports/fleet-backup-age.json`).

**The WhatsApp notifier** (`notify/whatsapp.ts`). Three utility templates ([`apps/fleet/whatsapp-templates.json`](../apps/fleet/whatsapp-templates.json) is the list to submit to Meta, with sample values; Hindi, Malayalam and Kannada are marked waiting for native review). The slots come from `Notice.brief`, which `texts.ts` writes per rule from counts and ids only. An Operator's optional number (`partners.whatsapp`, a new schema version) decides the route in `alerts.ts` and `licence.ts`: set, and mail steps aside for that notice; Geometer's `copy_to` numbers always get it. The webhook never carries the number.

**Terraform.** `modules/fleet_backup` (bucket in fleet's region, create and read only for the VM, 31-day delete rule, 7-day soft delete), the optional `fleet_whatsapp` and `fleet_backup_recipients`, three new secret containers. `terraform fmt` and `validate` are clean; nothing was planned.

**Tests.** `age`, `backup` (fake bucket and metadata server), `whatsapp` (fake Graph API); counts are in the commit message of the last commit of the branch. **Qualification:** no case's inputs are changed by this; fleet is not under a `geo-qual` case.
## Guard checks fleet's licence lease offline (8 November 2026, plan B13, ADR-0062)

Guard's half of B13, in `adapters/boundaries/guard`. Fleet's half (the lease, the wind-down, the vectors) is ADR-0059. The
agents repository was not edited: its change, exact, is in Deferred
[D83](Deferred.md#d83--guards-licence-check-b13-what-is-left-and-the-agents-repos-change-8-november-2026).

**`[licence]` in guard.toml** (`config.rs`, `Licence`). The block the bundle drafted, plus `owner_numbers` and
`recipient_field` (default `to`), without which the final stop could not let the owner's notice through. A list that
names an operation that must always go through (a refund, a cancellation, a read, a list, `get`, `lookup`, `patch`,
`delete`) is refused. Paths are relative to the file. A reload applies a changed block live.

**The whole file is read strictly.** `Config`, `[[agents]]` and `[[admins]]` refuse unknown fields and tables
(`deny_unknown_fields`), so a misspelt setting is refused by name instead of ignored. Every `guard.toml` the monorepo ships,
`geo guard start` writes and the bundle generates holds only known settings; no field was ever removed from `Config`.

**The verifier** (`licence.rs`) is fleet's `checkToken` in Rust:

- the same checks in the same order, with the same codes;
- Ed25519 with `ed25519-dalek` (`verify_strict`) over the first three parts as received;
- exact base64url, decoded and re-encoded;
- the version-1 payload read from the parsed JSON with the exact key counts, never through a serde struct, so a missing
  field is `wrong_shape` as in fleet;
- fleet's `newer_than`, `server_now`, `effective_state`, `takes_new_work` and `allows_recovery`, with fleet's
  signatures.

No new crate: both were in the lock.

**The keys** are built in by `build.rs`. It reads the file `GEO_GUARD_LICENCE_KEYS` names (absolute; one 64-hex public key
per line, as `licence key show` prints it), or else the committed `licence-keys.txt`, a placeholder with no key.
`src/licence_keys.rs` is the one parser, used by the build script (`#[path]`) and by the tests. A Guard built from the
placeholder verifies no lease and restricts nothing, and says so at start and in `/admin/status`. One built with RFC 8032's
key is flagged as a test build.

**What Guard holds and when it reads** (`Held`, `read`, `refresh_licence`, `spawn`).

- **The lease.** The newest good lease for its deployment. A missing, broken, foreign-key, other-deployment or older lease
  file changes nothing.
- **The time floor** is the clock, `seen.json`'s `newest_issued_at`, the lease's and the good extensions' `issued_at`,
  and the store's clock high-water mark. It is never lowered while the process runs.
- **Extensions** that name the deployment or `*` push the expiry out. One never lifts a stated wind-down.
- **When it reads.** At start, on a reload, and every second by a watcher thread started with the server (both
  transports). The watcher compares a SHA-256 of the files' contents and records a state change even when no file
  changed.

**Enforcement** is step 5a of `handle_call`, after authentication, the tenant and operation checks, the agent stop, unlisted
routes and the kill switch, and before the decision, so a suspended call makes no hold, approval or reservation.

- **The refusal** is a 402 whose `guard.code` and `reason_code` are `subscription_suspended` (`guard_fields` maps 402
  to it), with `sent`/`retry` `no` and a reason that starts `subscription_suspended:`.
- **The final stop** adds `stopped_refuses`, except a call whose recipient's digits are an owner's number.
- **Never refused:** refunds, cancellations, reads, lists, `patch` and `delete`.
- **Watching (shadow),** it is a would-refuse and the call is sent. Readiness is unchanged.

**The tripwire** (`selfcheck::run_licence`, merged into `run_tripwires` and `verify-bundle --config`). Every listed operation
a route reaches is sent through `classify` and `licence::refusal` (the same function as step 5a) with the shop in the
wind-down and in the final stop. It must be refused. The Razorpay template's tripwires go from 8 to 10, and
`tools/release/guard-image-smoke.sh`, the pathways doc and the runbook say so.

**Evidence and admin.**

- Each refusal is a `guard_decision` entry.
- `control:licence_lease_taken`, `control:licence_not_taken` (why, never the token) and `control:licence_state` record
  the rest.
- `GET /admin/licence` (and `licence` in `/admin/status`) shows the keys, the lease, the shop's entry and state, what is
  refused now, the time judged at, the extensions, and what was not taken.
- `geo_guard.licence_refusals` counts refusals by state.

**Templates.** The razorpay, whatsapp-cloud and google-calendar `guard.toml` end with the block (placeholder deployment,
shop and owner's number). The bundle's drift test then finds the same tables once the bundle writes it.

**Tests** (run one at a time under the machine's heavy-command limits, 8 November 2026):

- **With `GEO_GUARD_LICENCE_KEYS` set to `tests/fixtures/licence-test-key.txt`:** `--lib` 48 passed,
  `tests/licence.rs` 12 passed, `tests/licence_format.rs` 15 passed.
  - `licence_format` runs every fleet vector in place and asserts fleet's exact answer on each: 2 good tokens, 12 refusals
    by code, 5 replay cases, and 8 state cases (a server clock set back among them).
  - It adds cases the vectors do not sign: a payload that is not JSON, a shop with a field missing or added, a numeric
    id, a number past 2^53 - 1, an over-long token, another key.
  - It also checks the keys file, the `[licence]` checks, and that unknown settings are refused by name.
- **The whole geo-guard suite without the variable** (default features): 245 passed, 2 ignored (Docker). Two things
  failed:
  - the 12 of `tests/licence.rs`, by design: each stops at once and names the variable and the fixture;
  - `transport_tls`'s certificate-rotation test, because the provider stand-in did not start listening in time under
    the throttled machine. Its file passed 9 of 9 on a rerun.

  `tests/compile.rs` now loads and starts Guards from the templates with the `[licence]` block.
- **`geo-guard verify-bundle --config`** with the built binary, on the compiled Razorpay template and its `guard.toml`:
  `tripwires: passed 10 of 10, not self-testable 4`, as the pathways doc and the image smoke now say.
- **`R15-pg-whole-suite`**, the one case that runs the whole suite, sets `GEO_GUARD_LICENCE_KEYS` in its run line.
- **With `--features test-hooks`**, the tests that write a `guard.toml` of their own: `mcp_stdio` 4, `outbox` 4,
  `provider` 8 and `recovery` 6 passed.

**Limits.** Deferred
[D83](Deferred.md#d83--guards-licence-check-b13-what-is-left-and-the-agents-repos-change-8-november-2026). No
qualification case was run, and `qualification/status.toml` is unchanged.

## The workspace app removed; releases serve the builder flow (9 November 2026, ADR-0065)

The owner, 9 November: "Old workspace code: remove. [...] keep aspects that will be needed for builder flow." Builders'
local interface is the agents repository's panel and `geometer` command, with the Claude Code plugin; none of them used
the workspace. What they need from this repository is the Guard image, `geo-guard` and `geo-verify` on their machine (the
crash test of their own agent runs real Guards; a shop's export is checked with `geo-verify`), `geo` for the engine crash
test, and the CI image. The decision, the dependency map and the builder release are in
[ADR-0065](adr/0065-remove-workspace-app-releases-for-builders.md); what is left is
[Deferred D86](Deferred.md#d86--the-workspace-app-removed-what-stays-and-what-is-left-9-november-2026).

**Removed.**

- `apps/web` (146 files, the React workspace with its vitest, axe and Playwright suites) and `apps/desktop` (17 files,
  the Tauri shell with its own `Cargo.lock`): 42,898 lines of text (and the app's icons), nearly all of the change.
- In `geo-host`: the web embedding (`build.rs`, `GEO_EMBED_WEB`, `GEO_WEB_DIR`), static files (any address outside
  `/api` now answers one plain page that names the local API), the Desktop's folder picker and `shell` label, the
  browser terminal (`app::terminal`, the WebSocket bridge, axum's `ws` feature and the `portable-pty` dependency of
  geo-host; `geo shell` never used them), clips (`app::clip`), "Add the geo command" (`geo_link`), the Desktop's
  adapter-bundle path, and the test helpers that wrote the web's fixtures. `Cargo.lock` loses tungstenite,
  tokio-tungstenite, sha1 and rand.
- In `geo`: `geo open` is hidden and opens no browser; the help, `geo status`, `geo practice` and `geo assessment` no
  longer send people to a workspace. `geo mcp` starts no server and returns no links: `keep_check` names
  `geo regression keep <id>` for the person to run (D86 item 3), and a missing Docker answer says `geo doctor --fix`.
- `packages/init` no longer looks for `geo` inside `Geometer.app`.
- Release tooling: no web build (the Guard image's own build ran it), no npm notices or `sbom-web`, no `--desktop`, no
  `.dmg`, no app in `install.sh`, no Desktop manifests in `check_version.py`; `tools/desktop_smoke.py` and
  `tools/release/npm-notices.mjs` are gone.
- Qualification, by ADR-0057's convention: 15 cases (14 required: eight in R10, one each in R13, R15 and R16, two in
  R18, one in R19; and `D1-suggestion-web`, which was not) and `design.toml`. Each gate's gaps start with a dated retirement line, and
  the evidence directories stay. The case count goes from 239 to 225.
- `docs/user`: the workspace, grant-autonomy and recheck-automatically pages; the rest now says how to do each thing
  with `geo` (36 pages to 33).

**Kept, and why.**

- The loopback JSON API (`geo_host::open` and its route files, with its authorization and browser sign-in flow) and
  `geo open`, hidden: the R13 and Linux-runner scripts drive the installed `geo` through it (`relbase.Server`), six
  geo-host test files and R10-app-services and R10-signin-link-guard test host services through it, and `geo mcp`'s
  `check_fix` uses `open::start_problem_check`. `geo app worker` runs the checks it starts. D86 item 1 says when they go.
- All of `geo_host::app` except the terminal and clips: `geo ci`, `geo mcp` and the CLI share it.
- `apps/cli` (Rust), `apps/fleet`, `apps/model-gateway`, Guard, `geo-verify`, the contract bindings, `toolchains.lock`
  (Node stays for fleet, the init package and the bindings), root `package.json` (its one workspace is `contracts/ts`).
- `packages/init`, though it is no longer part of a release (owner's call whether to publish it again).
- The GCP runner image's Playwright install, because changing its Dockerfile forces an image rebuild (D86 item 5).
- `docs/design/desktop.md` and the ADRs that describe the workspace, as the record (ADR-0014, 0043, 0047, 0048 and 0051
  say what ADR-0065 superseded).

**Changed to keep working.** `restart_parity.py` (from `installed_ui.py`) keeps the host-restart half of the retired
installed-UI case as the new required case `R13-installed-restart-parity`. `guard_prove_installed.py` drives Guard
through the installed `geo`'s local API instead of the app's, and checks that Guard keeps serving after that server
stops. `two_candidates.py` and `rel.py` build no app; `license_check.py` expects the three Rust SBOMs and no npm
notices; `check_support_matrix.py` expects five flows. `docs/release-runbook.md` describes a release as the pieces
builders use, made by hand from the release Mac with no CI/CD, and adds two checks: `geo-guard` from the installer runs
the agents crash test, and the Guard image deploys with the agents bundle at the commit the release tags.

**Checked** (9 November, on the release Mac, through the heat lock). `cargo check --workspace --all-targets` and
`cargo fmt --check` for geo-host and geo pass. Tests, all passing: geo-host's library 241, `app` 9, `assessment` 9 (1
ignored), `authority` 12, `claims_words` 3 (it reads every `docs/user` page), `compare` 7, `guard` 4,
`model_setting` 19 (1 ignored), `prove` 7, `server` 6; geo's unit tests 33, `mcp_cli` 4, `status_cli` 2,
`first_run_cli` 6; geo-qual 16; geo-model-gateway 17; `packages/init` 10; `apps/fleet` 406 (1 skipped);
`tools/docs` 6; `tools/gcp` 29. Two tests needed changing on the way (`geo status` names a `geo` command for every next
step, including a level to grant; a POST to the removed clip address is a 405) and the assistant's Docker answer is the
plan's own next step. `license_check.py` passes 6 of 6 (notices 246,471 bytes, three SBOMs, and `sbom-own-licences.py`
finds every Geometer crate with its licence); `check_support_matrix.py` passes. `geo-qual check` finds no undeclared or
misplaced required case; 177 cases are stale (194 of the 225 cases list `Cargo.lock`, which this change edits, as an input), five
R13 case definitions changed, and `R13-installed-restart-parity` has no evidence. Nothing in R13 was run (D86 item 4).

## A tight release gate for the builder release (9 November 2026, ADR-0066)

The owner asked that release checks be kept tight, with nothing redundant delaying a release. [ADR-0066](adr/0066-tight-release-gate-for-builders.md) has the decision and a table of every case. How it works:

**What counts as the gate.** `tools/gcp/planner.py`'s `release_gate` reads `qualification/status.toml` and takes the required cases of gates at `locally_verified` or beyond, the only cases `geo-qual check` can fail a release on. `qual.py plan`, `submit` and `local`, and `tools/gcp/local_shard.sh`, select that set when given no selector. `--stale <file>` reads a `geo-qual check --json` report and selects the gate's cases that do not pass; `qual.py` never runs cargo itself, because on the release Mac that goes through the heat wrapper. On-demand and optional cases run only when named (`--cases`, `--gates`) or with `--all`.

**Freshness by what a case compiles** (`tools/geo-qual/src/crates.rs`). A case names the workspace crates it builds. `Workspace::load` reads the root manifest, each member's manifest and `Cargo.lock`, and scans each member's Rust files for `include_str!`, `include_bytes!` and `#[path]`. `closure` walks the lock from the named crates: a named crate's normal, build and dev edges, and normal and build edges of anything reached from it (the lock has no edge kinds, so the member's own manifest decides); external packages are followed to the end. `paths` adds a named crate's whole directory, the `Cargo.toml`, `build.rs` and `src/` of the others, every embedded file and what the crate declares, plus `rust-toolchain.toml` and `.cargo/`. `fingerprint` adds one line per external package, the member names and the root manifest less the member list, the release number and unused workspace dependencies. A case with no `crates` takes the old path unchanged, so its digest is the same as before.

Three declarations live next to the code they describe, in `[package.metadata.geo-qual]`: `geo-gateway-embed` builds `geo-gateway` from its build script with no Cargo edge, and uses `tools/zig-cc-musl.sh`; `geo-guard`'s build script reads `licence-keys.txt`; `geo-host` embeds the whole `Cargo.lock` only as an identity value in replay pins (`opaque`). `geo-qual` refuses a member with a build script and no table, an embed it cannot read, a command that builds a crate the case does not name (unless the case keeps `Cargo.lock`), and a case that lists both.

**Time.** The planner now aims at 20 minutes of cases per VM up to the quota of four, and weighs a case by its measured seconds plus five. `R11-inprocess-live` is two cases, by owned and independent cells. `rel.ensure_candidates` keeps one marker, `candidate-n1.json`, for the current tree's candidate whichever script asks, and takes the previous candidate from `ensure_previous`, which is cached by its fixed ref. `local_shard.sh` exports a persistent `GEO_R13_WORK`, so the R13 scripts share those builds. Playwright is gone from the runner's Dockerfile, so its tag changes and the next run first rebuilds the image.

Not run: no qualification case, no GCP call, no image build. What did run is in the ADR.

## The local API and the host features nothing reaches removed; keeping a check needs a person at a terminal (9 November 2026, ADR-0069)

The owner's decision 34 (9 November), on what the workspace removal left (Deferred D86). The decision, the list of what stayed
and why, and the case-by-case consequences are in
[ADR-0069](adr/0069-remove-local-api-and-unreached-host-features.md); what is left is
[Deferred D90](Deferred.md#d90--the-local-api-and-the-unreached-host-features-removed-what-is-left-9-november-2026) and D86.

**Removed.** `geo_host::open` (the loopback JSON API, with its two route files), `geo open`, the `server` test and the live R4
block that read the store through it; `authority.rs` (granting a level or a ceiling, expiry, step-downs, the grant-derived Guard
configuration, the review queue, Guard's backtest) and Guard's three hooks into it; `launch.rs`, waivers, typed confirmations and
the backtest, real-provider and person-confirmed conditions; the activity and containers views; `auto_recheck.rs`; the comparison
view; the approval card's context and history, approving up to an amount and denying with a reason; the dated audit export; the
readiness stage labels; the model-setup background manager; and a few `app::` functions with no caller and no test. `axum` and
`tokio` leave geo-host's dependencies.

**Kept although the brief listed them.** `geo app worker` (`geo prove incident-check` and `incident-keep` start workers through
it); `certlink.rs` and its tests (`geo certificate publish`); `trust.rs` and the condition checks (`geo status`), whose level now
comes from what Guard is doing and whose levels 4 and 5 ask for fewer conditions; `readiness::inspect` and its stage callback
(`geo ci` prints its progress from it).

**The scripts.** The R13 scripts and the Linux runner drive `geo` through its commands: a new hidden `geo app` with `start`
(a detached worker, so a script can SIGKILL it or stop it from another process), `show`, `stop` and `snapshot`; `geo guard` for the
Guard flow; `geo replay`; `geo regression list`; and `geo ci --json` for the pinned previous candidate, which has no `geo app`.
`restart_parity.py` has no host to restart, so it checks that a check outlives its starter and that separate processes read the
same records ("record parity"). **None of them ran;** they were checked for syntax, and the pseudo-terminal helper was exercised
against a small shell program.

**Keeping a check.** `geo regression keep` (and `geo prove incident-keep`) show what will be kept and ask yes or no, and refuse
when stdin is not a terminal. There is no flag and no environment variable around it. The test for the command runs it on a real
pseudo-terminal (the question, the allowed outcome named in it, a no and a yes) and without one (the refusal, with the old
`--yes`, `CI=1` and `GEO_YES` doing nothing). An assistant that can fake a terminal still gets through (D90 item 1).

**Release process.** `@geometer/init` stays and is published when it changes; Guard's image tag follows the release number. The
release tooling already took the tag as an argument, so only the runbook (sections 1, 9.3, 9.6, the rollback list) and the
example in `ghcr_index.py` changed. The agents repository still names the old image in `bundle/lib/server.ts` and elsewhere (D90
item 6).

**Answers to D90, 11 November 2026.** The owner answered the open questions; the code and docs now match.

- **Autonomy levels 2 to 5 retired (item 5).** `geo status` shows two readings only, read from what Guard is doing: level 0 "Not started"
  (nothing is watched or stopped) and level 1 "Guard on", with Guard's own sentence under it (watching only, or stopping calls). The
  level 2 to 5 names, their default conditions and "what the next level needs" text are gone, and with them the condition templates only
  they used (a rule held and its failure-rate bound, no open problem, a kept fix, days in shadow, a current certificate) and their tests.
  `conditions.rs` keeps `guard_watching`, which an action at level 0 shows as what turns Guard on. Guard's approvals, spend limits, exceptions,
  review queue and `geo guard promote --confirm-production` were not touched. I chose level 0/1 plus Guard's existing sentence rather than
  phrases such as "holds calls above X": the limits live in the policy bundle, which `geo status` does not read, so deriving them would be
  more than a small change (not done; it is the way to extend this page later).
- **Words (item 4).** The next-step kind `grant` is gone (its only job was to offer a ready next level), and the `#/p/<project>/...` workspace
  links in the next step and in conditions are now `project/<id>/...` (`conditions::route`, tested in `tests/trust.rs`). `geo status` takes
  a problem id from the last segment of a link, as before.
- **`--json` changes an outside reader would see** (the agents repository was searched read-only and reads none of them): `geo status --json`
  actions no longer carry the level 2 to 5 `next_level` objects (`next_level` is an object only for a level 0 action and asks for Guard
  watching; it is `null` at level 1, and its `ready` is always false); `level.current` is only 0 or 1; `next.kind` never says `grant`;
  `link` values changed from `#/p/<id>/...` to `project/<id>/...`. `geo ci --json` keeps the `autonomy_progress` key with the same shape;
  its level names are now "Not started" and "Guard on" (were "Shadow only" for level 1). The text headings of `geo status` and the `geo ci`
  summary changed to say what Guard does.
- **`geo mcp try keep --yes` dropped (item 2).** The command asks the same question as `geo regression keep` (the shared
  `person_must_confirm`) and refuses without a terminal; the flag is an unknown flag. Its test now runs on a pty (no, then yes).
  `docs/user/cli.md` and `troubleshooting.md` were updated; the MCP `keep_check` hint never named the flag.
- **Kept as they were:** the grant-file refusal (item 7), and the six on-demand cases (ADR-0066 item 3, with a dated status line there and a
  line for the release notes in the runbook, section 7). Item 3's test-only functions were left: none of them was made dead by this change.

**Size.** Lines in tracked files, leaving out `qualification/evidence` and the lock files, counted with the same command (git ls-files, wc -l) before and after: **328,689 at `45aa83b9` (main) and 319,284 at `d35d2820` (this branch, main merged in): 9,405 fewer**, of which code (Rust, Python, shell, TOML, TypeScript, JavaScript modules) is 274,538 and 264,957: **9,581 fewer**. Before the merge the same two counts were 328,212 and 318,808 at `32ce2aa2` and `598015b6`. Against `32ce2aa2` the diff was 1,165 lines added and 10,569 removed over 71 files. What went: `open.rs` and its two route files (2,541 lines with their server test), `authority.rs` (1,856) and its test file (1,127), `conditions.rs` and `trust.rs` test parts, `activity.rs` (450), `launch.rs` (203), `auto_recheck.rs` (348), `compare.rs` (384) with its test file (221), `app/containers.rs` (149), `guard/approval_context.rs` (525) and `guard/control.rs` (177), the scoped approval code in `guard.rs`, and the audit export in `certificate.rs`. What came: the hidden `geo app` commands (about 60 lines), the confirmation (about 50), `relbase.Host`, the ported tests, the new tests (the terminal tests, the grant-files refusal, the practice test), ADR-0069 and this note. Counted before this paragraph was added.

**Tests.** `cargo check --tests` of geo-host and geo-cli builds without warnings. Targeted runs, all passing: geo-cli `regression_keep_cli` 4 (the terminal test), `status_cli` 2, `ci_progress_cli` 2, `mcp_cli` 4, `certificate_cli` 3; geo-host `--lib` 218 (the port test `a_port_something_else_is_using_is_skipped` failed once on this shared machine, on a port another job held, and passed on its own and in the second run), `app` 10, `assessment` 9 (+1 ignored), `certlink` 4, `guard` 5 (one new: the refusal while grant files are there), `model_setting` 19 (+1 ignored), `trust` 15. The full `cargo test --workspace --locked --no-fail-fast`: 1,379 passed, 13 failed, 85 ignored (Docker and model tests). The 13: the 12 tests of `geo-guard --test licence`, which need a Guard built with the RFC 8032 test key (`GEO_GUARD_LICENCE_KEYS=.../licence-test-key.txt`, which R15-pg-whole-suite sets; the failure message says so) and are untouched by this change, and `checklist_docs`, which failed on main already (the docs page and `checklist.toml` disagreed about `people_decide` since the docs edit of ADR-0065) and was fixed here.

**Not run.** No qualification case, no GCP run, no `terraform`, no Docker-backed test, none of the rewritten Python scripts.
## Health at a glance from fleet (9 November 2026, ADR-0068)

The owner: builders "can still have Fleet, so that they can monitor the basic stuff" ([ADR-0068](adr/0068-fleet-health-at-a-glance.md), [D89](Deferred.md)). Built and tested against fakes on this machine; nothing was run against Firestore.

- **A `shops` list in the account summary** ([`health.ts`](../apps/fleet/src/health.ts), [`summary.ts`](../apps/fleet/src/summary.ts)), the same in `GET /v1/me` and `fleetSummary/{uid}`, for builders and Operators alike. Each shop: the day fleet last heard from it, Guards ready or not, the day of the last good backup and restore test, the open alerts (code, day, and the fixed `briefFor` sentences), and one `state`. The shape and the state words are in the fleet README.
- **One state, one function.** `healthState` gives `waiting`, `silent`, `attention`, `incomplete` or `ok`. A shop never heard from, one the latest heartbeat leaves out, one with no Guard and one with no snapshot yet each get their own word; nothing short of everything confirmed is `ok`. Silence uses the alert rule's own limit (`heartbeat_missing_after_s`), without the alert's start-up hold, so a quiet shop never reads healthy while the service warms up.
- **Nothing new is stored about shops.** Alerts are the open rows of `incidents`, the sentences are `briefFor`, the limits are the rules' thresholds, the shop list is `shop_plans`. Only `summary_sent` is new: a digest and a time per person, to know what was last written.
- **Cost.** Times are local days, so a heartbeat never changes the summary. A check every 5 minutes writes a person's summary only if its digest changed, and not within 10 minutes of that person's last write. A failed write is not recorded, so the next check tries again.
- **No customer data.** `test/health.test.ts` fails on any field it does not know, checks ids, days, states and counts by shape, checks each alert text equals `briefFor`'s, and checks that one person's summary never names another's shops.

## Pairing a builder's server by a one-time code (11 November 2026, plan item 14b)

The agents repository's `install.sh` sets up a builder's server with two questions, like Bitwarden's: the domain, and a pairing code. Fleet's side is
[`server-pairing.ts`](../apps/fleet/src/server-pairing.ts) and [`server-pairing-api.ts`](../apps/fleet/src/server-pairing-api.ts); the routes and
config are in the fleet README, "Pairing a builder's server". What is left is [D91](Deferred.md).

- **Who asks for a code, and how.** The account page already holds fleet's token (the Firebase swap, ADR-0058), so "Add a server" is one more
  route beside `/v1/me`: `POST /v1/me/pairing-codes`, with the same CORS and the same refusals. The account is read from `person_links` and the
  kind from `partners`, never from the token's `role` claim (ADR-0058, consequences: a route that acts for a person re-reads the records). Only
  a builder's account gets one, since an Operator's shops run on Geometer's server (`KIND_FOR_HOSTING`). The admin's `pairing code <account>`
  does the same until the page has the button.
- **Why a code and not the key.** A deployment key is a bearer secret for as long as the server runs; pasting one from a web page into a
  terminal leaves it in places (the clipboard, a chat, cloud-init's user data) for good. A code is worth something for two hours and once, and
  the key it turns into is made on fleet, sent straight to the server, and written there with mode 0600. About 117 random bits, kept by its
  SHA-256 only, so a copy of the database cannot be exchanged.
- **Once, exactly.** The exchange runs in one `BEGIN IMMEDIATE` transaction: it finds the unused, unexpired code, adds the deployment, the owner
  row and the key's hash, and marks the code used. Two exchanges of one code cannot both succeed; a refused one changes nothing.
- **What the exchange hands over.** The deployment id (it must be the server's `id`, which every heartbeat names, or fleet answers 403; it is the
  account's id and six random letters, so no digit run looks like a phone number to the heartbeat's checks), the `gfk_` key, fleet's licence
  key's public half (the install pins it at `init`, and refuses when it is not the key built into the release's Guard image, because every
  shop's deploy would be refused later), fleet's address, and a trial lease (decision 39: a production Guard runs no builder's shop without a
  lease, so a new server must not wait for its first heartbeat; a stand-in until `issueTrialLease` is merged).
- **What a code cannot do.** Nothing but `POST /v1/pair` looks a code up; it is not a sign-in, a deployment key or the admin token, and the panel
  never sees it. The exchange route answers no CORS (no website reads its answer), takes exactly `{code}` up to 1 KB, and limits each address
  to 10 tries a minute, counted before the body is read (the sign-in swap's limiter and address rule, shared). Every refusal of a code is the
  same 401, logged without the code.
- **Tests** (written 11 November, not run yet: the owner runs every test once, together). `test/server-pairing.test.ts` (the code's shape, who gets one and how many, the exchange once and before it runs out, the kind
  read at both ends, the trial lease's call site, deployment ids, the config section) and `test/server-pairing-api.test.ts` (both routes over
  HTTP, CORS, the key sending a heartbeat, the code refused as a sign-in, a heartbeat key and an admin token, the body rules, the rate limit,
  503 when off, nothing in the log).

## A release's Guard runs a builder's shop only under the lease; the builder's trial (11 November 2026, ADR-0070)

The owner's decision 39, checkpoint item 14c: "Make Guard refuse to run a builder's shop without a lease … Builders
would get a trial lease for testing." [ADR-0070](adr/0070-guard-requires-the-licence.md) has the decisions; this is how
they are built and why.

**First, the question asked: did Guard trust the key `geometer.json` pins?** No. `[licence]` has no key field (the file is
read strictly), and `refresh_licence` checks the lease with `built_in_keys()` only; no other caller of `check_lease`,
`check_extension` or `built_in_keys` exists in `src/`. A lease a builder signs with a key of their own is `unknown_key`
and never taken. The holes were elsewhere: no block meant nothing was checked, and no lease (or a lease that does not
list the shop) meant nothing was restricted. The bundle made both the default: `init --licence-key` was optional.

**The keys decide (`licence_keys.rs`).** `build_of` reads the kind of build from the keys alone: none (the committed
placeholder), the test key alone (test), or keys none of which is the test key (production). `build.rs` refuses the test
key beside any other (`check_mix`), so a release can never accept a lease anyone can sign. `licence::build()` is the
only place the kind is read; a `test-hooks` build (never shipped) can be told `production` by
`GEO_GUARD_TEST_LICENCE_BUILD`, which is how `tests/licence_required.rs` runs a release's rules on the test key.

**No licence (`Standing::Unlicensed`, `refusal_unlicensed`).** In a build with a key, `standing` returns `Unlicensed`
where it returned `Unrestricted`. The refusal does not use the block's lists: a block may list nothing, and the Guard in
front of a builder's own API has operations no list names, so a list-based rule would refuse nothing there. Everything
is refused but `never_refused_by_licence` (refunds, cancellations, reads, lists, `patch`, `delete`) and a call to an
owner's number that the wind-down's list does not name (the relay asks the shop's people about a held refund over
WhatsApp, so refusing it would hold money owed). The 402 has the shape the runtime already handles
(`GuardSuspendedError`), with `detail.state` `no_licence` and `detail.why`. The admin view adds `build`, `licensed`,
`state: "no_licence"` and `refuses_now: ["*"]`. The placeholder still restricts nothing, so every developer build and
the whole Guard suite without the variable behave as before.

**A missing lease is not a start refusal.** The brief asked to decide this carefully. Refusing to start would stop
refunds owed and the record, for a file that can be lost or not yet written; treating it as no licence from the start
keeps what is owed moving and pauses new work only. A new server is never stuck: pairing writes the trial lease before
the first deploy, and each shop is listed by the answer to the heartbeat that first reports it (within about a minute:
the heartbeat every 60 s, the deployer's pass every 10 s while `apply --watch` runs, Guard's watcher every second;
without the deployer running, the lease is taken at the next `deploy`). During that minute a new shop's connection
checks (reads) go through.

**The block is required only by a production build (`block_missing`).** The test build cannot require it: the
qualification case `R15-pg-whole-suite` runs the whole suite on the test key, and its harness Guards have no block.
`block_missing` is called from `check_bundle_for` (so start, rollout, rollback and `verify-bundle --config` agree), from
`Guard::new` for the stored policy (which can win over the file), and from `reload` (a file that drops the block is
refused with nothing applied, because it could not start again). Only a policy that serves `chat` alone runs without a
block: the model Guard. That is a structural test, not a flag a builder could copy into a shop's file without rewriting
the shop's policy and so losing its limits.

**Two `geo-guard`s in a release.** The downloads' `geo-guard` (`geo guard start`, `geo mcp proxy`) writes configurations
with no block, so a production build would refuse every one. It is now built with no key, and `build-linux.sh` and
`build.sh` refuse `GEO_GUARD_LICENCE_KEYS` in their environment. `build-linux.sh --guard-image-keys FILE` builds the
image's `geo-guard` a second time with the keys (geo-guard alone should be rebuilt; not measured) into `DIR/guard-image-ARCH/geo-guard`, and
the runbook builds the image from it with `--binary`. The smoke test's step 3b runs the Razorpay template with its block
removed and passes only when the image refuses to start: a placeholder or test-key image cannot pass as a release.

**Fleet's trial (`apps/fleet/src/trial.ts`).** The lease format is fixed and a server has no shops when it pairs, so
the trial cannot be one entry in the pairing's lease. It is two tables (schema 13): the account's trial (its end day)
and the shops it admitted. The servers it covers are the account's own, from pairing's `deployment_owners` (schema 12),
so whose server is whose is recorded once (integration, 11 November; the branch had a `trial_servers` table of its own). `issueTrialLease(account, server)` starts the trial once per
account, pairs the server, and signs the deployment's lease (`leaseFor`), which on a new server lists no shop.
`afterHeartbeat` first calls `admitTrialShops`, which admits each reported shop with no plan while the trial has days
and room (3 across the account's servers; a shop with no plan has no client-business name, so each counts as one), so
the very answer that first reports a shop lists it: `active`, `paid_through` and `expires` at the start of the end day,
`grace_days` 0. A plan wins over the trial. After the end the entries stay, and Guard and the runtime wind them down by
date (dates alone never make the final stop). The answer's `licence.trial_ends` gives the panel its line: since 12 November it is the
trial's last day (`trialLastDay`, the day before the end day), the same day the account page's `trialUntil` shows. The terms are
`TRIAL_TERMS`, one frozen constant. `licence trial start|show|extend` are the admin's commands; `extend` moves the end
later (at most 365 days past today, so a typo cannot give years), and the next lease carries it.

**Not done here, and why.** The pairing endpoint is another job's (`install-11nov`); its `trialLease` option is where
`issueTrialLease` goes (Deferred D92 item 3, with the exact call). Both jobs added a schema 12 (D92 item 4); on the
integration branch pairing is 12, the trial 13 and the paper signers 14.

**Tests: written, not run** (the owner's instruction of 11 November: every branch's tests run once on the integration
branch). Guard: `tests/licence.rs` (no licence: refused but what is owed and the owner's number; a lease that does not
list the shop; a lease signed by a key not built in), `tests/licence_required.rs` (new, `test-hooks`: start refused
without the block, shadow too; the model Guard runs without one and refuses a shop's policy rolled out to it; a reload
that drops the block is refused; only a built-in key's lease is taken; a lapsed lease is still the wind-down; a missing
lease file starts and refuses new work but not refunds), `tests/licence_format.rs` (the kinds of build and the mix
check), unit tests in `src/licence.rs`, and `tests/harness/licence.rs` (the lease helpers, moved out of
`tests/licence.rs` so both files share them). Fleet: `test/trial.test.ts` (new), `test/daily.test.ts` (the migration
test drops the three new tables). Checked: `cargo check -p geo-guard --features test-hooks --tests` and `cargo check -p geo-guard` (both clean: no error, no warning) and
`node --check` of every TypeScript file touched; `bash -n` of the three release scripts.

## The public list of paper signers (11 November 2026, plan item 17b, decision 40)

A shop owner checks a paper by scanning its QR or tapping its link, with no file: the link carries a signed summary of the paper after the `#` (the agents
repository's `modules/report/summary.ts`), and geometer.dev/verify checks its signature against a list of keys fleet publishes. Fleet's side is
[`paper-signers.ts`](../apps/fleet/src/paper-signers.ts) and [`paper-signers-api.ts`](../apps/fleet/src/paper-signers-api.ts), with the admin's commands in
`cli-signers.ts`; the routes are in the fleet README, "The public list of paper signers". What is left is [D93](Deferred.md).

- **Who signs a paper.** A server's panel holds one Ed25519 key (`secrets/panel/signing_key`, minted by the deployer) and signs every paper it makes with it:
  go-live certificates, the panel's monthly reports, evidence packs. One key per server, not per shop or per account. So on a builder's own server the builder's
  server signs, and on Geometer's Operator server Geometer's server signs every Operator's papers.
- **Why the list names Geometer, not the Operator, for an Operator's shop.** The page must never say an Operator signed something they did not. On Geometer's
  Operator server the Operator never holds the key, so the key is listed as `kind: geometer`, "Geometer". The Operator is still named: the paper's own "Set up by"
  line is inside the signed summary, and the page shows it as what the paper says, apart from who signed. A key per Operator, kept on Geometer's server, was
  considered and not built: Geometer would still hold it, so calling it the Operator's signature would be the same false claim with more keys to look after.
- **A key is attributed once.** A builder's key is shown as the account that owned the server (`deployment_owners`, from pairing or the admin) when the key was
  first listed, and never moves to someone else: if the server changes hands, the key shows no name (the new owner did not sign the old papers, and the old
  owner no longer holds the server). A key listed before fleet knew the owner gets the owner's name once, on the server's next claim.
- **How a key reaches the list.** The server sends `POST /v1/paper-signers` with its deployment key, its public key and a proof: a signature by that key over
  `geo-paper-signer/1\n`, the deployment id, `\n`, and the public key in hex. Without the proof a builder could list Geometer's key (or another builder's)
  under their own name and be shown as the signer of papers they never made; with the deployment id inside it, a claim cannot be replayed for another server.
  A key belongs to the first server that shows it holds it. Not the heartbeat: its contract is counts, versions and health only, and other jobs were changing
  it; not pairing: Geometer's Operator server is never paired, and a rebuilt server mints a new key without pairing again.
- **Where the list is published.** A public fleet route, not a Firestore document. Both let the page download the whole list and never ask about one key; the
  route is one source with no copy to keep in step, needs no change to the website's Firestore rules or a deploy, and was testable here. It answers CORS `*`,
  is cached for five minutes, carries an ETag and ignores its query string. The cost is that /verify depends on fleet being up (D93 item 3).
- **Named by default, and the opt-out.** `paper_signer_names` holds one row per account that chose; none means named. `signers named <account> no` (the admin,
  on the person's request) makes their keys `name: null`, which the page shows as "a Geometer builder" or "a Geometer Operator". It changes the public list
  only; a printed paper keeps the "Set up by" line it was made with.
- **Schema 14** (13 on its branch; the trial's took 13 at integration) adds `paper_signer_keys` (public halves only, the claiming server as a plain column so a key outlives a server row) and `paper_signer_names`.
  It follows pairing's schema 12 and the trial's 13; the downgrades in `test/daily.test.ts` (to version 1) and `test/badges.test.ts` (to 8) now drop every table schemas 12 to 14 made,
  children first (pairing's were missing before, so both tests would have failed on integration-11nov).
- **Tests** (written 11 November, not run yet: the owner runs every test once, together): `test/paper-signers.test.ts` (a proof made by the agents
  repository's `signerClaim` holds here, claims for another server or with another key refused, first claim wins, the per-server limit, withdrawal, who each
  key is shown as, the opt-out, a server changing hands, the list's fields and order, and both routes over HTTP with CORS, cache, ETag and the query ignored).
## A builder's servers for the account page, and the panel's address in the heartbeat (11 November 2026, plan item 14b part 2a)

[`servers.ts`](../apps/fleet/src/servers.ts) answers `GET /v1/me/servers`, beside `/v1/me` in `auth-api.ts` with the same token, refusals and CORS, for the
account page's servers list (the page itself is part 2b, after the site's restyle).

- **Whose servers.** The ones paired with the signed-in person's own account (`deployment_owners`, made by pairing), oldest first. The account and its kind are
  read from the records; an Operator (whose shops run on Geometer's server) and a person with no linked account get an empty list, not a refusal, as `/v1/me`
  answers `{}` for them.
- **What each server carries.** Whether fleet hears from it (reporting, quiet past `heartbeat_missing_after_s`, or waiting for its first heartbeat), the day it
  was last heard, its bundle's version, the panel's address, the trial's last day, and every shop fleet knows there (with a plan, or named by a heartbeat)
  with the same health object the summary carries and its licence line from `licence.ts` (`answerFor`). No key, hash or contact address.
- **The panel's address comes from the server.** Fleet does not know a builder's domain, and the domain can change; so the heartbeat gains an optional
  `panel_url` (the panel's https address alone, at most 200 characters, nothing that looks personal), kept with the rest of the last heartbeat. The bundle sends
  it only in that shape, because one field fleet refuses refuses the whole heartbeat. A link only: signing in stays the panel's own.
- **The trial's last day** (`trialUntil`) is `trialUntilOf(billing.licence)`: the server's account's trial, its last covered day (the day before `ends_on`).
  Wired on the integration branch, 11 November, with the pairing's trial lease (`issueTrialLease`).
- **Tests** (written 11 November, not run yet): `test/servers-api.test.ts`.

## A shop that pays its own WhatsApp is not billed for it (12 November 2026, plan decision 42, item 11c)

In the pilot a shop on Gupshup self-serve pays Meta's charges and Gupshup's fee from its own Gupshup wallet. Geometer never holds that money, so fleet must not meter or bill it, even though the shop still sends messages. The bundle already sends zero WhatsApp counts for such a shop, but `messages` still produced the provider fee in `whatsappCost`, and `settleWhatsApp` debited the Operator for it.

Fleet now accepts an optional `usage.whatsapp_paid_by: "shop"` (any other value is refused like any unknown value). Billing keeps it per shop in `shop_wa_payer` (schema 15: the latest heartbeat that carries `usage` wins, with `changed_at` moving only when the value does; a shop that never sends it leaves no row and behaves exactly as before). One function, `whatsappCost`, takes it (`paidByShop`) and returns nothing ours, so the month line and the settlement cannot disagree. `settleWhatsApp` moves its cursor to the last closed day and debits nothing; the cost view's WhatsApp line is `not_ours` with the reason "not ours: paid from the shop's own WhatsApp account" and no rupee figure (the CLI table shows "shop's"); an invoice shop carries `whatsapp_paid_by_shop` and the notes name it. The AI cap, the allowance and the extra-message blocks do not read the flag. Only the current flag is read, so closed days from before a shop said so are not charged either.

## The identical call after a no is refused for a day (12 November 2026, ADR-0061 addendum, the owner's decision)

Before this, a builder's agent learned of an owner's no by sending the same call again, and Guard opened a new request, so the owner was asked again minutes
later. Now, for 24 hours after a person denies a held call, Guard refuses the identical call at once and opens nothing
([ADR-0061, addendum](adr/0061-approval-by-several-named-people.md#addendum-12-november-2026-the-identical-call-after-a-no-is-refused-the-owners-decision)).

- **Where.** `engine.rs` `hold_for_approval`, after the pending request is looked for and before a new one is made, so it only ever replaces "open a new
  request": a pending request is still joined (B37), a usable approval still used. It returns `HoldResult::DeniedRecently`, and the enforce `Hold` arm
  refuses with `denied_reply`: 403, `refused_by_policy`, `retry: no`, `reason_code: denied_by_approver`, `detail {approval, status: "denied",
  denied_at_ms, until_ms}`. The decision is saved as a prevented refusal that names the denied request.
- **What is identical.** The approval digest (tenant, principal, tool, operation, arguments without the approval field), but not the policy: a no is about
  the call, and a new policy must not reopen it. `GuardStore::denied_since` finds the newest denial decided after now less `DENIED_REPEAT_MS` (24 hours), on
  SQLite and Postgres. No schema change: denied requests were already kept.
- **Naming the denied request** (the approval field) was already refused ("approval ... is denied"); it now carries the same `reason_code` (`Verdict.coded`).
- **The words** start with "the person asked to approve this exact call said no" and never with a rule id or a word about running out, because the agents'
  runtime reads both (`refusalKind`, the expiry check in `releaseHeld`).
- **Docs.** `guard-for-pathways.md` has the row in the table and a section, "Refused because a person said no"; "The retry after an approval" no longer says
  the same call is held again.
- **Tests** (written, not run): `tests/approvals.rs` gains `a_call_a_person_denied_is_refused_for_a_day_without_asking_again`. It covers the reply's fields
  and words, no new request, the named request, another amount, payment and agent, a new policy, a Guard started on the same store, and both ends of the
  24 hours. `approvals_expire_and_can_be_revoked`, `one_deny_refuses_and_nobody_who_asked_decides` and `tests/compile.rs`'s approve-and-deny test expected a new
  hold after a deny and now expect the refusal (also for someone else asking for the identical call, and with no new request for the committee). `cargo check -p geo-guard --tests` was run
  through the lock; `cargo test` was not.
- **What is left:** [D94](Deferred.md#d94--the-identical-call-after-a-no-what-is-left-12-november-2026).

## A prompt alert when a WhatsApp token cannot be renewed (12 November 2026)

The agents bundle renews each Gupshup shop's app token through its token refresher, and a renewal that needs a person is unfinished work of two kinds,
`whatsapp_token_renewal` (renewing fails, or there is no token) and `whatsapp_token_credential` (the server's universal token ends within 7 days). The
heartbeat already counts them in `open_obligations`, but `work_waiting` alerts only after 2 days, and an app token lives 23 hours.

- **The rule.** `whatsapp_token` ([`rules.ts`](../apps/fleet/src/rules.ts)) is raised at the first heartbeat whose open work has either kind (`TOKEN_WORK_KINDS`), after
  the usual open grace (60 s, so a single missed read of the refresher, which marks every shop failing for that minute, does not alert alone). It is one incident per
  shop: while either kind stays open nothing more is sent, a switch from one kind to the other is not a second alert (the incident keeps the words it opened with),
  and it recovers when both are gone. `work_waiting` leaves the two kinds out, so the shop is not told twice.
- **Who hears it.** Like the other service alerts: the deployment's contact by mail, or the Operator by WhatsApp when one is registered (`buildNotice`), with
  Geometer's copy. It counts in the shop's daily incidents, because the shop's messages stop.
- **The words** ([`texts.ts`](../apps/fleet/src/texts.ts)). Renewing failing: "WhatsApp token not renewed", what happens when the token ends, and the first thing to
  check ("geometer logs refresher", then "geometer gupshup-token <file>"). The universal token ending: "Gupshup token ending soon" and how to hand in a new one. The
  WhatsApp brief says the same in a sentence each; the two kinds have plain words wherever work is listed.
- **The heartbeat was not changed.** The bundle sends the kinds today (agents `bundle/services/ops.ts` `heartbeatTick`), but only for a shop whose export counts are
  known, because `open_obligations` is the whole gauge and a partial one would close the other kinds here. A shop exported in the last 15 minutes is covered; one
  deployed minutes ago is not until its first export (its panel's list shows it at once).
- **Tests** (written, not run): `test/service-counts.test.ts` (alerted within minutes, once, to the builder; no second alert on a switch of kind; recovery; the
  universal token's words; never a `work_waiting` for the token kinds; nothing from a bundle that sends no counts) and the new rule's entry in
  `test/whatsapp.test.ts`. `test/alerts.test.ts` and `test/health.test.ts` cover it through `RULES`.

## Open joining for local Operators, their limits and the pilot's free months (14 November 2026, decision 53, ADR-0071)

Before this, only the owner made an Operator record (`partner add`), so a person who signed in on geometer.dev met a dead end: their card publish was a 403,
the panel needed an invitation from the server's command line, and nothing said what came next. The owner decided on 14 Nov: **open to anyone**, the
plan fee **free until 31 Mar 2027** for every shop in the pilot, with limits the owner can change. [`partner-programme.ts`](../apps/fleet/src/partner-programme.ts)
holds all of it; every number is the config's `partners` section.

- **Joining** (`POST /v1/me/partner`). The signed-in person sends a fresh Firebase ID token with the join, so fleet reads the email and phone Firebase
  verified (its own token carries neither). Fleet makes a `kind: "partner"` record and links the sign-in (`person_links.how` gains `join`; schema 19 rebuilds
  the table as schema 17 did). It is keyed on the sign-in (`partner_joins.uid`): joining again, or after removing the link, returns the same Operator, never a
  second one with fresh free months. The terms version and the 18-or-over statement are recorded. A typed WhatsApp number is **checked** only when it is the
  number Firebase verified; a card shows only a checked number, and an Operator made by joining is never linked to anyone by its email or number. Joins are
  limited per address per hour and per day in all. The answer carries a new fleet token, because the old one's role is stale.
- **The live-shop limit and the pause** are checked inside `registry.setShopPlan`, the one writer of `shop_plans`, for a shop new to that Operator. The pause
  and an owner-set limit are records, so they hold everywhere; the config's limit (for an Operator who joined) and the free months need the `partners`
  config, which the admin's two ways in pass through `createBilling`. A paused Operator gets no panel ticket and no card; their shops keep running.
- **The free period** (owner, 14 Nov: "All free until 31 Mar 2027"; `partners.pilot.free_until`) is a grant per shop, written once in the same transaction as the
  plan and never deleted (`pilot_shops`), so it cannot restart; it holds the `free_until` of the day it was made. Invoices have no proration, so a month is
  wholly free or wholly charged: free when its first day is on or before `free_until` (March 2027 free, April 2027 the first charged month; a mid-month
  `free_until` frees the straddling month, so a promised-free day is never charged). A shop given after `free_until` gets no grant, and the caps (3 an Operator,
  50 in all) count grants. `invoiceFor` charges a free month 0 and keeps the
  list price beside it, with `free_until` and a note; an all-free month issues as `nothing_due` (collect.ts), so the wind-down never counts it. This is the
  invoice line's own zero, not `invoice waive` (a whole invoice, by hand) and not the builder's trial (a shop with no plan): an Operator's shop needs a plan to
  be metered and listed in the lease. (The branch's first rule, N invoice months from a shop's start for Operators who joined before a day, was replaced the same day.)
- **The summary** gains `freeShops` (the last free day of each shop still free), `paused` and `liveShopLimit`, each left out when there is nothing to say, so
  no summary is rewritten for Operators without them.
- **The panel ticket** (`POST /v1/me/panel-ticket`, [ADR-0071](adr/0071-partner-panel-signin-ticket.md)): a five-minute, one-use `gp1.` ticket signed with
  the licence key the Operator server already pinned, for that server only. The panel checks it offline and keeps one account per Operator id.
- **Tests**: `test/partner-join.test.ts`; the three rewind tests drop the new tables. **What is left:** [D96](Deferred.md#d96--open-joining-for-local-operators-their-limits-and-the-pilots-free-months-what-is-left-14-november-2026).

## One sign-in for both roles, badges that count care, and no custom agents on Geometer's servers (14 November 2026, decisions 54, 55 and 56)

- **One sign-in, both roles** (decision 54, "Yes, one sign-in"). `person_links` keeps one row per sign-in and kind (`kind`, copied from the record, which never
  changes kind; schema 19 rebuilds the table), so a sign-in holds at most an Operator's record and a builder's. `POST /v1/me/builder` turns on building with the
  same sign-in (a `kind: "builder"` record, `b-` and ten letters, through the same join code, terms and limits, the WhatsApp number optional and the email
  taken from the Operator's record when Firebase verified none); a builder joins as an Operator the same way. The records stay apart: shops on Geometer's server
  are an Operator's on Operator plans, client businesses on the builder's own servers pay the builder licence. The token gains `roles`; `GET /v1/me` merges the two
  summaries (the Operator's plan, balance, free months, pause and limit; both records' shops and badges); pairing and the servers list use the builder's record,
  the panel ticket the Operator's, the card the Operator's when there is one. A builder's record made by joining has no live-shop limit and never free months.
- **Badges count care** (decision 54, "Care badges"; `badges.ts`). Kept: Three months kept, First report sent, Innovator. Retired: First shop live and Three
  shops live (schema 19 deletes their awards and corrections, as schema 9 did for Second language). Added from records fleet already has: Kept running and
  Reports sent at 3, 6 and 12 months, counted in total per shop (a month counts for Kept running when the shop was live on 15 or more days with the Operator,
  the invoice's rule; Reports sent counts the different months with a report reaching the owner). The evidence rule is unchanged. Fixed within a day, Tuned when
  asked and Brought by the street wait for records fleet does not keep.
- **No custom agents on Geometer's servers** (decision 55). `registry.pairingRefusal` gives an own agent on a `geometer` deployment no plan; the agents bundle
  refuses `agent add`, `check` and `deploy` on a server whose panel runs in hosted mode. The own-agent billing tests moved to a builder's own server.
- **A small company running its own agents** (decision 56) is a builder: the same ₹199 licence and limits, nothing new in code (the limits are words on the site
  and the pricing source, and fair use already names a business above 5 agents in the invoice's notes).


## A faster release (15 November 2026)

The release of 14 to 15 November took about six hours (the owner's account and the session's notes). The recorded case times (evidence manifests) show that
the cases were not the cost (the whole gate is about 125 minutes of case time on the runner and 22 on the Mac): the cost was the order of work (the version bump after the gate, which
made the R13 release-file cases stale again), a quota that allowed one VM at a time, fix-and-rerun loops, the Mac building the same
candidates over and over, and binaries built one architecture after the other on the throttled Mac. What changed, and why each part is
shaped as it is:

- **`tools/release/version_guard.py`** reads the previous release from git's own release tags (`v<version>`), so there is no second file to
  keep in step, and refuses a *release* requalification of a tree whose version equals it. "A release" is the `--release` flag
  (`GEO_RELEASING=1`) because ordinary development requalifications keep the version and must not be refused. `qual.py submit` reads the
  version from the commit it uploads, not the working tree.
- **`tools/release/precheck.sh`** runs, through the machine lock, what failed most: the version, the release scripts' syntax and
  `tools/gcp`'s unit tests, geo-guard's whole suite with the licence test key (its licence tests panic without it), geo-gateway's TLS tests
  and R13's store and ops units, then the stale report. There are no unit tests for the R13 scripts themselves (they run the whole candidate),
  so "their unit parts" is a parse check; it is a pre-check, not a second gate.
- **`qual.py release-build` and `release-collect`** build the Linux files on one runner VM per architecture with the same `build-linux.sh` the
  Mac runs, from the same `git archive` the gate uses, and download them with a digest check; `release.sh --linux-prebuilt` assembles
  `SHA256SUMS` and `release.json` with the one existing writer. No second system: the same Batch job spec, bucket, image and `task.py`.
  The runner image gained cargo-deny, cargo-about and cargo-cyclonedx at the Mac's versions. Release binaries are built *after* the
  gate: four gate VMs use 32 of the 40 CPUs, and two build VMs beside them would make 48.
- **aarch64 on a native Arm VM** (owner's yes, 15 November): `t2a-standard-8`, chosen because T2A_CPUS is already 96 in the project, it exists in us-central1-a, -b and -f, and it is cheaper than C4A, which has no quota entry (`GEO_GCP_ARM_MACHINE` switches). A Batch job has one machine type, so `release-build` submits one job per machine, each with its own plan file (`GEO_PLAN_FILE`). The runner image became one amd64+arm64 image under one tag (buildx in Cloud Build; the Arm half has no compiled tools, so the Arm task takes the notices from the x86_64 task). `--arm-mode qemu` keeps the earlier emulation path as the fallback.
- **Four VMs by default** (`planner.DEFAULT_PARALLELISM`), the quota constant now 40 (requested by the owner, not measured here).
- **Two cases left the Mac for the runner** (`R0-clean-build-without-donors`, `R13-licenses-notices-sbom`) and two exact copies went on
  demand (ADR-0066's addendum). No case that needs the previous candidate runs on the runner, so there is no warm cache of it there.
- **The release window** is a rule in the runbook, not code: `heavy.sh` already has `HEAVY_FAST`, `HEAVY_JOBS` and `HEAVY_COOLDOWN`.

**What was not run.** No GCP job (the owner's instruction), no gate, no Docker proof, no release build. Tested: `tools/gcp`'s unit tests (40,
including the version guard, the release plan and its job spec), `bash -n` over the scripts, `version_guard.py` on this repository. The runner
build path is therefore untested end to end: Deferred D98 says how to verify it, and the Mac build is still the runbook's fallback.

**Images, early checks and the proof's rule (same day, owner: "add it").** The release VMs now also build, push and test the images, so the Mac does not
spend about 20 minutes on them: each VM builds its own platform's Guard, model gateway and CI image from the binaries it just made, pushes them as OCI
images to a staging Artifact Registry repository (`geometer-release-staging`, created by `bootstrap.sh`), pulls them back by digest and smoke-tests that
digest (the Guard smoke test gained a `/admin/licence` check for fleet's kid, `test_key` false and `build` production, read from a sibling container because
the image has no shell). OCI from the start is what lets the publish step copy by digest (`crane copy`) and keep the digests the owner approved:
`ghcr_index.py` used to rewrite Docker-format manifests, which changes the digest, and its new `--digest` mode keeps them. The local checks that do not need
the binaries moved into `early-checks.sh`, run during the gate. The Docker proof records its provenance (git trees of `bundle/` and `modules/`, the Guard's input
digest, phases and sizes) so a release can skip it, run a core set or run all of it by a rule that is unit tested. The registry layer cache for the CI image
needed a docker-container buildx builder, which the OCI push needs anyway, so it was simple enough to add. Nothing here has run on a VM.

## "Partner" becomes "Operator" in words people read (16 November 2026)

The owner asked for the local person who sets up and looks after shops' AI agents to be called an **Operator** ("more action oriented and clear"). This change renames only what a person reads: fleet's command-line help and replies, the texts fleet sends or shows (errors, notices, alerts), `apps/fleet/README.md`, the user guides in `docs/user/`, the runbooks, the infrastructure README and runbooks, the variable descriptions in Terraform, and the comments that describe the role. A few scripted passes did the repeated cases and the diff was read after; the fleet tests (575 tests, none failing) assert the new words. Identifiers did not change: the `partners` table and its columns, `partner_id`, `partnerOf`, the routes (`/v1/partners`, `/v1/me/partner`, `/v1/partner-cards`), the CLI words (`partner add`, `--partner`, `kind partner`), the config section `partners`, the Terraform names (`partner_server`) and the deploy labels. Those need a data migration and are Layer B.

The word "operator" already meant the person who runs a server (the Guard admin port, the ledger's operator role, fleet's `licence trial` commands, the model gateway's prices). So the two meanings never meet in readable text, those places now say "admin" ("the admin's commands", "the admin port"); the identifiers (`Access::Operator`, `operator:<admin id>`, `OPERATOR_SECRET`, `geo-guard/operators`) are unchanged. Headings that changed got their links fixed in the same files (for example `#joining-as-an-operator-...` in `apps/fleet/README.md`).

## A call carrying Kannada or Hindi text is decided, not answered with a 500 (25 November 2026)

The agents' WhatsApp template test found the Guard answering an operation outside an agent's list with **500 "internal error in the Guard"** instead of
the 403 every refusal gets. The list check (`engine.rs` `handle_call`, "agent ... is not authorized for ...") was never the fault: it already answered 403,
and `tests/bypass.rs` already showed it. The call's body was. It was a Kannada template, and recording the call's arguments
(`decision_skeleton` → `util::redact_args`) runs `geo_contracts::redact::looks_like_credential` on every string. Its bearer check sliced the text at byte
7 (`&v[..7]`), which falls inside a character of Kannada, Hindi or Malayalam text (three bytes each). The handler panicked, and the transport answers a
panicking handler with that 500 (`transport/mod.rs`, `serve_request`). This runs for every authenticated call before anything is decided. So it was not
only refusals: an **allowed** call whose arguments held such a string (a template in Hindi, a customer's name in Kannada) was answered 500 and not sent.
The line dates from R4a, so every Guard built before this fix, the release images included, has it.

- **The fix.** `looks_like_credential` compares the first seven bytes as bytes (`as_bytes()[..7].eq_ignore_ascii_case(b"bearer ")`). Its other callers
  (geo-host, geo-replay, geo-env and the gateway) get the same fix. The Guard's form-body decoder `unpct` had the same kind of slice
  (`&s[i + 1..i + 3]` after a `%`) and now reads the two hex digits as bytes. A raw non-ASCII letter right after a `%` in a form body (Gupshup takes
  forms) panicked the same way.
- **What a refusal looks like now** with such text: 403, `refused_by_policy`, `sent: no`, the Guard's words ("agent runtime-glow-salon is not authorized
  for submit_template", or "... is not a route this policy covers"), and the decision saved as a prevented refusal, exactly as for ASCII text.
- **The other "not in the list" paths** go through the same recording and were checked with the same text: an unlisted path, a method the policy does
  not list for a covered path, an MCP tool the policy does not name, and an MCP tool outside the agent's list. A `Host` header naming another service
  chooses nothing: the Guard has one provider, and the header does not pick the destination. A real internal error (a handler that panics for another
  reason) is still a 500.
- **Tests.** `crates/geo-contracts/tests/redact.rs` `text_in_any_script_is_classified_without_panicking`, and `tests/bypass.rs`
  `text_in_any_script_is_refused_or_sent_like_any_other_call_never_a_500`. The second covers each path above in Kannada or Hindi, a form body with a
  letter after `%`, the decision record (the text kept as written), nothing refused reaching the provider, and an allowed Hindi send that goes through.
  Both failed before the fix with `end byte index 7 is not a char boundary`.
- **What is left:** [D102](Deferred.md#d102--a-guard-that-panics-says-sent-no-25-november-2026).

## One folder per product in the public repositories (27 November 2026, decision 67)

`geometer-verify` and `geometer-releases` hold one folder per Geometer product instead of one repository per product. Today's content is `agents/`
(`geometer-verify/agents/` is the Cargo workspace root; the release notes are `geometer-releases/agents/releases/<V>.md`); Geometer Trust lives in `trust/`.
`tools/release/export_open.py` writes only `agents/` (every allow-list path is relative to that folder; `PRODUCT = "agents"`), keeps the root files
(README with a Products table, LICENSE, NOTICE, SECURITY.md, `.github/workflows/agents-ci.yml`) hand-written, and its leak check treats `trust/**`,
`.github/workflows/trust-*.yml` and `.github/workflows/gateway-release.yml` as owned by the Trust exporter (never written, deleted or scanned) while still
rejecting every other stray file. A new product adds a folder, a row in each root README's Products table, and an `OTHER_EXPORTERS` entry. GitHub release assets
and their download URLs do not depend on these folders, so `install.sh` and the site's download links are unchanged; only links to markdown files and
`cd geometer-verify` build instructions changed.
