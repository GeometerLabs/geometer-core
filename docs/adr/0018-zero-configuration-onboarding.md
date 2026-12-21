# ADR-0018: Zero-configuration onboarding: inferred declarations, kept outside the project

Status: accepted, 29 September 2026. Implemented in `adapters/discovery/infer` (new crate
`geo-infer`), `crates/geo-host/src/infer.rs`, `crates/geo-host/src/app/readiness.rs`,
`crates/geo-env/src/tools.rs` (two additive declaration fields) and the web onboarding screen.
Evidence: the `ONB-*` cases in [onboarding.toml](../../qualification/cases/onboarding.toml).
Builds on [ADR-0010](0010-external-declarations.md) (declarations outside the project),
[ADR-0009](0009-deterministic-rule-pipeline.md) (candidates and review) and
[ADR-0015](0015-recording-double-and-model-proposals.md) (the recording double).
Plan: [§7 item 1](../../../docs/engine/plan.md).

## Context

The owner's requirement is that the whole system is automatic: a person must not learn
Geometer's concepts or write declarations that can be inferred. Until now every agent needed a
hand-written `.geometer/tools.toml` (tool contracts and doubles), `tasks.toml` (how to run the
agent) and often `rules.toml`, plus a Compose model for a repository that has none. The
declarations of the enrolled agents were written by the qualification author after reading the
agent's source, which is the interaction R12 must count.

Stream D learned what a wrong effect class costs: undeclared reads in pr-agent were planned as
effects and cut every baseline (a lost reply is offered on every effect, and an undeclared
operation is an effect). Inference therefore has to be right about reads first.

## Decision

### Inference produces the files a person would have written, and the host stores them outside the project

`geo-infer` reads a project (files only: it executes nothing, and no MCP server is ever started
on the host) and returns TOML/JSON text in the formats the hand-written declarations use:
`[[tool]]`/`[[model]]` blocks, `[[task]]` blocks, fixture files for the recording double, and a
Compose model plus Dockerfile when the project has neither. Everything downstream (plan, Explore,
replay, workloads, digest pinning) is unchanged, because the result is handed on exactly like
`--declarations`.

- **Not in the project.** Writing changes the revision and stales evidence. The generated
  declarations directory lives in the Geometer home
  (`<home>/onboarding/<project>/declarations/<key>/`), keyed by the project revision, the
  declarations, the answers and the observed traffic it was built from; it is written once, never
  modified, and deterministic (no timestamps), so its digest pins a finding like any other
  declarations directory. `geo explore --save-declarations <dir>` (and `geo onboard`) export it for
  review; an existing file is never overwritten.
- **Declared wins.** When the project (or `--declarations`) has declarations, the generated files
  are the declared text verbatim with inferred blocks appended for what it does not cover
  (per tool host, per agent service). A project whose declarations are complete gets no generated
  directory at all: its files are used as they are, byte for byte. The **merge report** lists what
  was declared, what was inferred, what agrees, and each conflict (with "declared kept"), by
  comparing the declarations with what inference alone says about the same hosts.
- **Every fact has a source and a confidence** (`certain`, `likely`, `assumed`): an environment
  variable, an OpenAPI description in the repository, a pinned provider description, source code,
  observed traffic, an MCP annotation, the HTTP method, the README, a package script, a CLI entry
  point, the Dockerfile, `action.yml`, a driver script in the image, or "you answered".

### What is inferred, and from where

1. **Endpoints.** Variables of the planned services whose value is an http URL to a host that is
   not another service; host-only settings joined to their protocol (`GHE_HOST` + `GHE_PROTOCOL`);
   URL literals in files baked into the image (Dockerfile heredocs such as an agent's
   `agent.json`). A model endpoint is told from a tool endpoint by variable name, host name or the
   OpenAI-compatible `/v1` base path. https endpoints cannot be intercepted: they are reported and
   never bound.
2. **Operations**, in order of authority: an OpenAPI/Swagger document in the repository whose
   `servers` name the host; a **pinned provider description** shipped with Geometer (GitHub REST,
   vendored by `tools/vendor_api_descriptions.py` with source commit, SHA-256 of the source, license
   and trimming rules; MIT); calls found in source (`env["PAYMENTS_URL"] + "/v1/refunds"`, with
   the method from the nearest client call); and **observed traffic** from one baseline trial.
   Only the provider's core operations are declared up front; the rest of its description is a
   catalogue that observed calls are matched against. The recording double's spec travels in an
   environment variable, so it has a size budget (observed and core operations are kept first).
3. **Effect class** from HTTP method semantics (GET/HEAD/OPTIONS read; POST/PUT/PATCH/DELETE
   effect) or MCP annotations (`readOnlyHint`, `destructiveHint`, `idempotentHint`, read from
   manifests and source in the repository). A POST that reads like a query (`/search`, `/list`) and an
   MCP tool with no annotation whose name is not clearly a write are **`unknown`**: they are treated
   as effects (conservative), reported as assumptions, and get no rule. Reads are never guessed
   from a name.
4. **Entity key** (the footprint of a call): the path parameters every parameterised operation of
   the tool shares (`owner`, `repo`), else the identifier-like argument most operations carry.
   Operations without them are *keyless*: their access (read/write) is declared with an unknown
   scope, so a read stays a read (no lost reply is offered) and conflicts conservatively with the
   tool's writes. One key shape per tool, as `tools.toml` already required.
5. **Intent key** (what makes two calls the same request): path parameters, the request fields a
   description requires, and the body fields every observed call carried; unsupported when nothing
   names an argument, for a provider operation the agent has not been seen to make, and for an MCP
   tool declared idempotent. Two identical requests are one intent, so a retried or redelivered
   call is a duplicate and a different request is not.
6. **Idempotency header** only where a description declares one or the code sends one.
7. **Agent tasks**, in order: your answer, `action.yml` (a node action run as Actions runs it, with
   a webhook event synthesised from the provider's description and made coherent with the
   fixtures), README usage examples, driver scripts in the image that take a JSON task, package
   or pyproject scripts, an entry file whose argument handling says how it is invoked
   (`json.loads(sys.argv[1])`, argparse, click, commander). Setup, test and build commands, servers
   that never finish and external tool runners are not tasks. For each agent, **a variant runs the
   same request twice** (a retry, a redelivered webhook, a re-run job); whether that duplicates an
   effect is for the candidate rule to say. Placeholders (`<pr_url>`) take values from the tool
   world's own fixtures (a pull request the description's examples describe).
8. **A Compose model** for a project that has none: a Dockerfile becomes the agent service with its
   endpoint settings (`os.getenv("PAYMENTS_URL")`, `.env.example`) pointed at hostnames the tool
   world answers and its credentials given test values; a node GitHub Action with a committed
   bundle gets a generated Node image, the GitHub context Actions sets and its inputs as
   `INPUT_<NAME>`.

### Observed traffic: one baseline trial

Static evidence says which routes the code mentions, not which the agent calls or with which
arguments. When inference has tools with no observed traffic and a runnable task, `explore` first runs
that task once with the tool world answering, reads each recording double's request log and
refines. The log now keeps the *names* of the body keys, query parameters and idempotency-like
headers of every request (matched or not, never values) and every `tools/call` to an MCP tool no
operation declares. The scripted model stand-in gains a **tour**: for a task it does not know,
when the agent offered tools with the request, it calls each once with arguments built from the
parameter schema, so a baseline trial exercises every tool the agent has without a task written for
the stand-in. Both are additive; the trial runs in the sandbox tool world (never on the host, never
against a real service), and its result is stored per revision.

### Rules are candidates (Q67)

Inference writes no `rules.toml`. The existing contract template turns every effect operation
with an intent key into an at-most-once **candidate**; candidates run in Explore, are labelled
candidates, and never gate CI or policy until a person reviews the exact digest. An `unknown`
effect class yields no candidate.

### One grouped question, and every intervention is counted

What cannot be established (how the agent is started, what an MCP server's tools are, a choice
between ways to run a module) is one grouped question, each item with a recommended default:
"Which command starts your agent? Suggested: python /srv/worker.py". It is surfaced in readiness,
the workspace (a suggested answer to accept or change) and `geo onboard`; an answer
(`--answer id=text`, `POST /api/projects/{id}/answers`) is stored in the home and becomes a fact
with source "you answered". Questions shown and answers given are counted per project (R12
measures them). `geo explore` without runnable tasks and with an open question stops before any
environment starts and prints the question.

## Consequences

- The R4 refund agents, the r6/r7 fixtures and an independent GitHub Action are onboarded with no
  declarations; the measured results, including what was missed, are in
  [Explanation §18](../Explanation.md#18-zero-configuration-onboarding) and the qualification
  ledger. Declared runs are unchanged (complete declarations bypass inference).
- Inference is textual and heuristic: every fact is labelled, unknowns stay conservative, and the
  parity harness (`onboarding_parity.py` (retired, ADR-0057)) reports misses instead of
  hiding them. [Deferred D21](../Deferred.md#d21--zero-configuration-onboarding-limits) lists them.
- Files of other streams changed additively: the recording double's request log
  (`double/recording.rs`), the scripted stand-in (`model.rs`), `apps/cli/src/main.rs`,
  `crates/geo-host/src/{app.rs,open.rs,explore.rs}` (hooks), the corpus manifest and
  `tools/agent_corpus_run.py` (zero-configuration entries have no declarations). The contract
  schema is untouched: inference facts, questions and interventions live in a JSON sidecar
  (`inference.json`) and in the home.
- The user-visible readiness changed shape: at most one grouped question (with items) instead of
  a card per need, and a "worked out automatically" section in plain words.

## Reconsideration triggers

- a model-assisted proposer for tasks and tool schemas (local models only) behind the same
  labelling, once the heuristics' misses are measured (R12);
- TLS endpoints (R11 cell): calls to `https://api.stripe.com` constants cannot be simulated yet;
- more vendored providers (Stripe's form-encoded bodies need a form-aware double) and
  webhook-driven agents beyond GitHub;
- HTTP-service agents (chat endpoints) as tasks, and multi-actor scenarios inferred from
  services that share a tool (the r6 desk race);
- executable MCP tool discovery inside the tool world's sandbox (never on the host).
