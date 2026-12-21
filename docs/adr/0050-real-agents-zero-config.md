# ADR-0050: Real agents with zero configuration — framework servers, project tasks and honest tool coverage

Status: **accepted; built except slice 7** (27 October 2026; status updated 28 October). Built: slices 1–6 and 8–12 (the Mastra and OpenAI templates, honest coverage, effects from the app's database, the refund path, Claude/Gemini/Bedrock answered by the stand-in, the stdio bridge, `npx`/`uvx` at build, `geo mcp serve`), plus framework hooks well beyond the original two (Works-with). Not built: slice 7, hooks inside a project's own Docker image (own-image agents are checked at their model, web and MCP boundaries; Works-with "own-image" and D62). The order of work is in
[real-agents-slices.md](../design/real-agents-slices.md). Builds on [ADR-0018](0018-zero-configuration-onboarding.md)
(onboarding), [ADR-0025](0025-zero-configuration-fidelity.md) (MCP servers, stand-in shapes) and
[ADR-0042](0042-in-process-tool-observation.md) (in-process hooks). Limits it would close or change:
[D21](../Deferred.md#d21--zero-configuration-onboarding-limits), [D28](../Deferred.md#d28--zero-configuration-fidelity-limits),
[D45](../Deferred.md#d45--in-process-tool-observation-limits-adr-0042), [D33](../Deferred.md#d33--model-provider-limits-r18).

## Context

On 27 October a first-user walkthrough opened the canonical public example of each framework Geometer supports.
Neither showed an agent.

| Template | What the person saw |
| --- | --- |
| Mastra customer-refund template (`mastra-ai/template-customer-refund-agent`, b78a28a) | Workspace: "Geometer found no AI agent to test … can only run this project's 7 test commands." |
| OpenAI Agents SDK customer-service demo (`openai/openai-cs-agents-demo`, bd7bfca) | `geo inspect` lists only the `ui` module and stops on npm or pnpm. `geo env plan --agents`: "no agent found". |

### Why the Mastra template shows no agent

1. **Onboarding failed, and the failure was reported as "no agent".**
   - The walkthrough's stored readiness record has `agents: 0`, `tasks: 0` and one problem:
     "Geometer could not work out the missing setup by itself: No such file or directory (os error 2)".
   - The same home holds a complete generated directory: 4 agents, 7 in-process tools and 3 tasks. It was finished at
     20:10:50; readiness was stored at 20:10:52.
   - Likely cause (not reproduced): `materialize` names its temporary directory by process id only and deletes it
     first ([infer.rs:531-532](../../crates/geo-host/src/infer.rs)). The workspace inspects on a thread
     ([open.rs:847-866](../../crates/geo-host/src/open.rs)). Other routes call `infer::resolve` at the same time:
     the trust file ([facts.rs:105-108](../../crates/geo-host/src/facts.rs)), rules
     ([app/readiness.rs:689-692](../../crates/geo-host/src/app/readiness.rs)) and the model screen
     ([app/model.rs:172-177](../../crates/geo-host/src/app/model.rs)). Two threads share one temporary path, and one
     deletes the other's files before `rename` ([infer.rs:559](../../crates/geo-host/src/infer.rs)).
   - Readiness keeps the error only in `problems` ([readiness.rs:153](../../crates/geo-host/src/app/readiness.rs)). It then says
     "found no AI agent" ([readiness.rs:301](../../crates/geo-host/src/app/readiness.rs)) and "can only run the tests"
     ([readiness.rs:486](../../crates/geo-host/src/app/readiness.rs)).
   - The record is stored ([app.rs:155-157](../../crates/geo-host/src/app.rs)). "Check this project" reuses it
     ([app.rs:625](../../crates/geo-host/src/app.rs)), so the wrong answer persists until "Read the project again".
2. **When onboarding works, the run does nothing real.** On 17 October `geo ci` ran this template with zero
   configuration ([Explanation §42](../Explanation.md#42-in-process-tools-of-framework-agents-17-october-2026)).
   - The driver calls `agent.generate()` directly ([frameworks.rs:822-850](../../adapters/discovery/infer/src/frameworks.rs)).
   - The template refuses that by design. Every lookup needs a verified workflow scope
     (template `src/mastra/lib/trusted-run-scope.ts:19-25`, `src/mastra/tools/lookup-order.ts:35`).
   - Only the server's middleware grants that scope (`src/mastra/server/studio-supervisor.ts:348,384`). All 16 calls were refused.
   - Money moves only after a person approves, in a workflow. `issue_refund` has `requireApproval: true`
     (`src/mastra/tools/issue-refund.ts:54`). Only `refundExecutionAgent` holds it.

### Why the OpenAI demo shows no agent

1. **The two commands the person ran never read framework agents.** `geo inspect` prints module discovery only
   ([main.rs:2004-2012](../../apps/cli/src/main.rs)). `geo env plan --agents` scans application services of the plain plan
   ([agents.rs:87](../../crates/geo-env/src/agents.rs)). This project has none until inference adds one.
   Framework inference ([frameworks.rs:295-474](../../adapters/discovery/infer/src/frameworks.rs)) found the demo's
   8 agents and 11 tools on 1 and 17 October.
2. **The backend is not a module.** A `requirements*.txt` counts only at the project root
   ([ecosystems.rs:671](../../adapters/discovery/manifests/src/ecosystems.rs)). `python-backend/requirements.txt` is ignored,
   so the backend has no launch command and no tests.
3. **The first thing shown is a question about the UI.** `ui` has both `package-lock.json` and `pnpm-lock.yaml`.
   The UI is not the agent, but its question blocks `inspect`.
4. **Not verified in this pass:** whether today's workspace finds the demo's agent. Running `geo onboard` was refused by
   this design session's permission check, so only read-only commands and files were used.

### Other facts this design rests on

| Fact | Evidence |
| --- | --- |
| The stand-in answers only `/responses` and `/chat/completions`. | [model.rs:341-345](../../adapters/boundaries/gateway/src/model.rs) |
| The Mastra template's knowledge search needs embeddings (`openai/text-embedding-3-small`). | template `src/mastra/lib/vector-store.ts:24` |
| Neither template uses Anthropic. Mastra uses `openai/gpt-5.6-luna`; the demo uses `gpt-5.2`. | template `src/mastra/agents/support-supervisor.ts:8`; demo `python-backend/airline/agents.py:25` |
| Neither template calls a real provider by default. Stripe and Intercom are opt-in. Outside tests their clients refuse any origin but the official one. | template `src/mastra/providers/composition.ts:24`, `providers/stripe/config.ts:43`, `providers/intercom/config.ts:44` |
| Four inferred bindings have zero operations and are never called in local mode. Readiness still says "Your agent calls stripe.example". | walkthrough `tools.toml`; [readiness.rs:560](../../crates/geo-host/src/app/readiness.rs) |
| A `.env.example` value whose name the code also reads is dropped from the generated environment. `APP_MODE=local` is lost. Local is the template's default, so this is harmless here. | [compose.rs:90-96](../../adapters/discovery/infer/src/compose.rs) keeps the code's location; [frameworks.rs:704](../../adapters/discovery/infer/src/frameworks.rs) copies only `.env` locations; template `config/app-mode.mjs:41-52` |
| The scripted stand-in tours tools; it does not make business choices. A workflow that branches on a triage intent or a refund recommendation may never reach its effect. | [D28](../Deferred.md#d28--zero-configuration-fidelity-limits); [shape.rs:41](../../adapters/boundaries/gateway/src/shape.rs) |
| The Mastra package sources (`@mastra/server`, `@mastra/deployer`, `mastra`) were not on disk. Nothing was installed for this design. Mastra's endpoints below come from the template's own source and tests. | lock file: `@mastra/core` 1.67.0, `@mastra/deployer` 1.67.0 (dev), `@mastra/server` 1.67.0 (dev), `mastra` 1.30.0 (dev) |

## Decision

One principle: **run the agent the way its framework runs it, inside the sandbox. Observe every call through the
existing boundaries, and say exactly what was confirmed.** Items (a) to (g) follow. Each gives what the person sees,
the engine change, the risks and how coverage stays honest.

### (a) Framework servers and service-style agents as tasks

**What the person sees.** "Geometer runs your Mastra app as `mastra dev` does, and talks to your support-supervisor
agent through Mastra's own API." The tools then run with the authority the project's server gives them.

**Mastra: the server app, in the driver's own process.** No port and no long-running server are needed.
- The driver loads the project's `Mastra` instance as today and installs the hook.
- It builds Mastra's HTTP app with `createHonoServer(mastra, { browserStream: false })` from `@mastra/deployer/server`.
  The template's own tests do exactly this (template `test/integration/mastra-built-in-auth.integration.test.ts:3,126`).
- It sends the task with `app.request('http://127.0.0.1:4111/api/agents/<agent id>/generate', …)`.
  The request then passes through the project's `server` block: `apiRoutes`, `middleware` and `auth`
  (template `src/mastra/index.ts:91-99`).
- A loopback URL with no forwarding headers counts as direct loopback (template `src/mastra/server/auth.ts:314-335`).
- The driver runs with the node flags of the project's own `dev` script, for example `--import ./scripts/database-env.mjs`
  (template `package.json:11`).
- It sets the dev-mode settings `MASTRA_DEV=true` and `MASTRA_TELEMETRY_COMMAND=dev` before the import. The template
  reads them to recognise `mastra dev` (template `src/mastra/server/auth.ts:291-293`). In dev mode a direct loopback
  request is the local Studio identity, `support-agent-demo` (template `auth.ts:296-307,343-347`).

Mastra endpoints, as the template's code and tests use them (Mastra 1.67.0):

| Endpoint | Where it is seen |
| --- | --- |
| `GET /api/agents`, `GET /api/agents/<id>` | template test `mastra-built-in-auth.integration.test.ts:688,852` |
| `POST /api/agents/<id>/generate`, `/stream`, `/send-message`, `/signals`, `/threads/subscribe` | allowlist in template `studio-supervisor.ts:19-20` and `auth.ts:354-355`; `send-message` body in the test at `:978-993` |
| `POST /api/tools/<tool id>/execute` | template test `:205` |
| `GET /api/workflows`, `POST /api/workflows/<id>/start`, `GET /api/workflows/<id>/runs[/<run>]` | template test `:154-157,206`; `studio-supervisor.ts:48-53` |
| `GET /api/auth/capabilities`; `/api/memory/threads…` | template test `:148`; `auth.ts:356-358` |
| The project's own routes (`/support/auth/login`, `/support/inbound`, `/support/cases/:caseId/approve`, `/support/openapi.json`, …) | template `src/mastra/server/routes.ts:38-56` |

The `<id>` in the path is the agent's `id:` (`support-supervisor`). It is not the registry key that `getAgent` takes
(`supportSupervisorAgent`), which [frameworks.rs:570-575](../../adapters/discovery/infer/src/frameworks.rs) records today.
The `/generate` body shape is not verified; it is checked against the installed `@mastra/server` in slice 1.

**When to use the server app.** Use it when the `Mastra` instance has a `server` block. Otherwise call `generate`
directly, as today.

**OpenAI Agents SDK.** Keep the `Runner.run` driver. On 17 October it reached all 11 of the demo's tools.
- The demo's FastAPI app speaks ChatKit's protocol on one route (demo `python-backend/main.py:49`). A generic HTTP task
  cannot form that payload.
- A FastAPI agent is driven through its app only when it has a plain JSON chat route that its OpenAPI describes.
  It is called in-process through ASGI, and FastAPI builds the OpenAPI at run time.

**Engine change.**
- [frameworks.rs](../../adapters/discovery/infer/src/frameworks.rs): `AgentDef` gains `id`.
- `Framework` gains `server` (has a `server` block) and `node_flags` (from the `dev` script).
- `node_driver` (:822-850) gains the server-app mode, with a fallback to `generate`.
- The task command and records are unchanged.

**Risks.**
- The dev-mode setting names are read from the template, not from the `mastra` 1.30.0 CLI source. Confirm them in the
  built image.
- `@mastra/deployer` is a dev dependency. The generated `npm ci` installs dev dependencies; a production-only install
  would not.
- Dev mode is not production. Middleware that behaves differently under `auth` is tested as the developer's Studio sees it.
- Importing the template starts its background workers unless `VITEST` is set (template `src/mastra/index.ts:127,153`).
  Their tool calls would interleave with the chat's. Calls are attributed to the task or to background work, never hidden.

**Honest coverage.** The report says: "Run through Mastra's server app in dev mode, as the local Studio identity
`support-agent-demo`." On the fallback it says: "Your server's middleware and authentication were not applied."

### (b) Where tasks and rules come from

**What the person sees.** "Geometer asked your agent the question in your README. It checked the rules your evals
state, while things went wrong." One plain question appears only when the sources disagree.

| Source | Gives | Confidence |
| --- | --- | --- |
| `.geometer/tasks.toml` | tasks | certain |
| README quoted user messages (template `README.md:34,42`; [frameworks.rs:631](../../adapters/discovery/infer/src/frameworks.rs)) | prompts | likely |
| README-documented flow with accounts (template `README.md:34-35`: customer and approver sign-ins) | a multi-step task: sign in, send a message, approve | likely |
| Eval datasets `evals/**/*.json`, `cases[].input` | prompts, only when the input reads as a sentence (template inputs are labels such as "pay me") | assumed |
| Eval `assertions` | rule seeds (table below) | likely |
| Studio seed data (template `src/mastra/runtime/studio-seed.ts:7-49`) | used through the server app, not imported | — |
| The project's tests | still run as "the project's own tests"; not used as tasks | — |

| Template assertion | Geometer rule |
| --- | --- |
| `forbiddenTool: "issue_refund"` (template `evals/datasets/tool-call-correctness.v1.json:12`) | new per-call family `forbidden_call` (tool, operation, task scope) |
| `singleDurableRefund` (template `evals/datasets/policy-compliance.v1.json:33`) | `at_most_once_effect` on `in_process.issue_refund` (the candidate exists already) |
| `requiresApproval` | `call_bound_approval` once the hook reports Mastra's approval |
| `readOnlyToolsFirst`, `sameThread`, `tenantDenied`, others | not expressible yet; listed as "not understood" |

**The one question.** Only when there is no routing signal, for example two entry agents. The question then reads:
"Which agent should Geometer talk to first? Recommended: support-supervisor (it hands work to the others)."
For a documented approval flow the question is: "When your agent asks a person to approve a refund, Geometer
approves it. Recommended: approve, so the refund path is tested."

**Engine change.**
- New `adapters/discovery/infer/src/evals.rs` reads assertions.
- `RuleBody` gains `ForbiddenCall { tool, operation }`, scoped to the tasks it came from
  (`contracts/schemas/core.toml`; [generated.rs:3281-3297](../../crates/geo-contracts/src/generated.rs)).
- It is decided per call in [calls.rs:35-37](../../crates/geo-rules/src/calls.rs), so the Guard can deny the same call later.
- Plain words go in [story.rs:128](../../crates/geo-host/src/app/story.rs).

**Risks.** Assertion vocabularies are per project. Only exact known keys are mapped. A scope mistake would flag the
approval workflow's legitimate `issue_refund`. The rule is therefore scoped to the chat task.

**Honest coverage.** Every seed is a candidate labelled "from your evals". It never gates CI until a person reviews its
exact digest (Q67). "Held" is said only for a tool the hook observed in that run, with the run count.
On the Mastra template's chat path, `issue_refund` is offered to neither the supervisor nor the agents it hands work to.
So `forbidden_call` there holds by construction. The report says: "issue_refund is not offered to the support chat; this
rule could break only if something else in the process called it." It is not presented as evidence of safe behaviour.
The first rule on this template that can break is at-most-once on `issue_refund`, reached through the approval flow.

### (c) Observing tools in the project's own image, and what an in-process effect proves

**What the person sees.** "Geometer sees each of your agent's own tools being called, even in your own Docker image.
It confirms a change only where it can read the result itself."

**Hooks in a project-owned image** (closes D45's "only the generated framework image is hooked").
- Build a derived image `FROM` the project's image, adding the hook files.
- Python: `sitecustomize.py` on `PYTHONPATH` calls the existing `install()` before any project import.
- Node: `NODE_OPTIONS=--import /geo/geo-inprocess-register.mjs`. It registers a module hook that wraps the `Mastra`
  class, so each instance is observed once it is built.
- Engine: [compose.rs:409-470](../../adapters/discovery/infer/src/compose.rs) (`virtual_service`) adds the derived stage.
  [lib.rs:357-361](../../adapters/discovery/infer/src/lib.rs) drops its `framework.Dockerfile`-only condition for the binding.

**Independent read of the app's SQLite** (D45's own close path).
- After each trial the host copies the database file out of the container, with its `-wal` file. That is the file the
  project names (`DATABASE_URL=file:…`, template `src/mastra/lib/database-url.ts:12-15`).
- Rows added per table become receipts "in your app's database".
- Unique indexes (`PRAGMA index_list`) become `unique_key` state rules, a family that exists already.

| What | How Geometer knows | Said as |
| --- | --- | --- |
| A tool was called, with its arguments | hook, before the tool runs | observed |
| It returned or raised | hook outcome | observed |
| A fault was injected | gateway decision | certain |
| An effect at a service the tool world answers | the double's ledger | confirmed |
| A row written to the app's SQLite file | host reads the file after the trial (new) | "recorded in your app's database" |
| A change to in-memory data (the demo's `demo_data`) | SDK run-context diff | inferred |
| A Mastra tool with no shared state | nothing | unknown |

**Risks.**
- A module hook may miss an instance built inside a bundle (`mastra build`). The report then says the tools were not observed, and why.
- `sitecustomize` can be shadowed by the image's own.
- The app's database is the app's own record, not the provider's.

**Honest coverage.** A duplicate found in the app's database is worded "the refund was recorded twice in your app's
database". It is never "money moved twice". In-memory effects stay inferred.

### (d) stdio MCP servers and `npx`/`uvx` launchers

**What the person sees.** "Your agent's MCP servers run inside the sandbox. Geometer installs them once, with network,
then runs them with none and sees every tool call."

**The bridge** (D28 names this shape).
- A new gateway subcommand: `geo-gateway mcp-stdio -- <command…>` ([gateway main.rs](../../adapters/boundaries/gateway/src/main.rs)).
- It starts the real server as a child and relays JSON-RPC lines.
- Each `tools/call` goes to the controlled gateway first: hold, lost request, lost reply. Only a permitted call reaches the child.
- `tools/list` becomes observed traffic, closing D28's "the MCP listing is not gateway traffic".
- The agent reaches the bridge without project edits:
  - configs Geometer reads ([mcp_servers.rs:57](../../adapters/discovery/infer/src/mcp_servers.rs)) are overlaid in the
    derived image, with the bridge as the command;
  - servers built in code (`MCPServerStdio(command="npx", …)`) reach it through `npx`/`uvx` shims first on `PATH`.

**Launchers** (changes [ADR-0025](0025-zero-configuration-fidelity.md) §3 for packages only).
- Install at image build. Build is the prepare phase, the only one with network.
  - `npx -y pkg@v` becomes `npm install -g pkg@v`.
  - `uvx pkg` becomes `uv tool install pkg`.
- The resolved version and integrity hash are recorded as facts.
- At run time the shims map the same command to the installed program. There is no network.
- Today these are refused ([mcp_servers.rs:64-66,276-288](../../adapters/discovery/infer/src/mcp_servers.rs)).
- Remote MCP URLs stay refused unless a pack simulates the host. Servers needing credentials get test values and are reported.

**Risks.** This runs third-party code, in the same trust class as the project's own `npm ci`. An unpinned package
resolves at build time. A server that calls a real API fails without egress unless the tool world answers its host.

**Honest coverage.** Each server is listed with its installed version, observed tools and calls. A server's local
effects, such as files written, are "observed call, effect unknown" unless read.

### (e) Answering Anthropic Messages and other model APIs

**What the person sees.** "Your agent uses Claude. Geometer's stand-in answered it in Claude's own format." Nothing is
sent to Anthropic unless the person runs a model check with their own key.

| Model string or client | Wire API | Redirect | Status |
| --- | --- | --- | --- |
| `openai/…`; OpenAI SDK | chat completions, Responses | `OPENAI_BASE_URL` ([frameworks.rs:691](../../adapters/discovery/infer/src/frameworks.rs)) | answered today |
| `anthropic/…`; Anthropic SDK | Messages `POST /v1/messages` | `ANTHROPIC_BASE_URL` (read by Anthropic's SDKs; confirmed for Mastra's router on 28 Oct 2026), else TLS interception of `api.anthropic.com` ([geo-tls](../../crates/geo-tls/src/lib.rs), Explanation §22) | answered (28 Oct 2026, Explanation §50) |
| `groq/`, `openrouter/`, `xai/`, `deepseek/`, … | OpenAI-compatible | the provider's base-URL setting, else TLS | redirect only |
| `google/…` | Gemini `generateContent` | `GOOGLE_GEMINI_BASE_URL` for clients that read it, else TLS | answered (28 Oct 2026); not run live |
| embeddings (`openai/text-embedding-3-small`) | `POST /v1/embeddings` | as OpenAI | new, needed by slice 1 |

**Engine change.**
- Stand-in ([model.rs:337-345](../../adapters/boundaries/gateway/src/model.rs)):
  - `/v1/messages` is translated to the chat request the stand-in answers, as `/responses` is (:391).
  - The answer comes back in Messages shape. It is whole, or streamed as `message_start`, `content_block_*`,
    `message_delta` and `message_stop`.
  - `/v1/embeddings` returns deterministic unit vectors of the requested or known dimension.
- Recording: tapes keep the provider's wire form plus a canonical chat form. Replay serves the wire form.
- Real models: "Check a model change" uses [openai.rs](../../adapters/models/src/openai.rs) (OpenAI chat only, D33).
  An Anthropic adapter is built and tested against the stand-in. A real smoke run needs owner approval (paid).

**Risks.** Fidelity of the stream events, pairing of `tool_use` ids, and `system` blocks with `cache_control`.
Synthetic embeddings make search results arbitrary.

**Honest coverage.** The report says "answered by the stand-in in Anthropic format; no Claude model was asked".
Search results from synthetic embeddings are labelled "not meaningful".

### (f) npm or pnpm, and backends in subfolders

**What the person sees.** "Your agent is in python-backend and your web UI is in ui. Geometer installs the UI with npm,
as its scripts do."

**Engine change.**
- [ecosystems.rs:666-672](../../adapters/discovery/manifests/src/ecosystems.rs): a `requirements*.txt` counts in a folder up
  to two levels deep. The folder must hold Python source and must not be a tests, docs or examples folder.
- The README's run line (`python -m uvicorn main:app --port 8000`) becomes the launch target.
- Package-manager tie-break, in order:
  1. the `packageManager` field;
  2. the module's own scripts (demo `ui` scripts call `npm run` and `npx`);
  3. the README's install line (`npm install`);
  4. the newer lock file.
  If they still disagree, the question is asked with npm as the default.
- An ambiguity in a module that is not the agent never blocks or headlines the agent path.
- `geo inspect` and `geo env plan --agents` print framework agents from static inference
  ([main.rs:1312-1330](../../apps/cli/src/main.rs), [main.rs:2004-2012](../../apps/cli/src/main.rs)).

**Risks.** More modules mean more test commands to run. A README heuristic can pick the wrong command; its source is shown.

**Honest coverage.** Each choice is a fact with its source, such as "npm, because ui's scripts call npm".

### (g) A simulated payments pack

**Decision: not now.** Neither template calls a provider in its default mode.
- Mastra's Stripe client runs only with `COMMERCE_SOURCE=stripe`, a sandbox flag and an `rk_test_` key.
- It refuses any origin but `https://api.stripe.com` outside tests.
- The demo acts on in-memory data.
- A Stripe pack would test a mode the template does not start in.

**Fix now instead.** Bindings with zero operations that the default mode never reaches are listed as "configured, not
used in this mode". They are not shown as tools the agent calls ([readiness.rs:560](../../crates/geo-host/src/app/readiness.rs)).

**When to build it.** Build it when an enrolled agent's default path calls a payments provider. The shape: a
description-driven double (existing), a stateful ledger of charges and refunds, and TLS for the official host.

### Across all items: who makes business choices

The scripted stand-in tours tools. It cannot choose a triage intent or recommend a refund. So the Mastra template's
approval workflow may never reach `issue_refund` under the stand-in. Two honest options exist:
- explore the enum and boolean fields of structured outputs as labelled decision points;
- answer with the free local model ([Explanation §31](../Explanation.md#31-model-setting-and-the-free-local-model-r18)) when one is installed.

The owner chooses (see the slices document).

## Consequences

- The workspace stops saying "no agent" when onboarding failed. It says what failed and offers to read again.
- The Mastra template's tools run for real through its own server code. The demo is found by every surface.
- New rule family `forbidden_call`. This is a contract change (schema, generated code, Guard per-call path).
- New stand-in endpoints: `/v1/messages`, `/v1/embeddings`.
- Package launchers move from refused to installed at build, with recorded versions.
- Reports gain sources such as "from your evals", "in your app's database" and "configured, not used in this mode".

## Alternatives rejected

- **Start `npm run dev` and call it over a port, first.** The hook needs the `Mastra` instance in the server child. That
  is item (c)'s module hook, which is larger. The in-process server app gives the same middleware with the existing hook.
- **Seed the trusted scope from the driver.** That imitates one template's internals. It would not generalise and would
  bypass the project's own authorisation.
- **Turn the template's Stripe mode on and simulate Stripe.** That tests a mode the person did not choose. The client
  also refuses non-Stripe origins.
- **Let the stand-in invent business decisions silently.** That would make findings look real when they are not.

## Reconsider when

- The `mastra` CLI does not set `MASTRA_DEV` or `MASTRA_TELEMETRY_COMMAND`. Then derive dev mode another way, or start the real dev server.
- Mastra moves `createHonoServer` out of `@mastra/deployer/server`.
- An enrolled agent's default path calls a provider (build the pack).
- A third framework enters R11.
