# ADR-0042: Observing and controlling the in-process tools of framework agents

Status: accepted, 17 October 2026 (plan section 7 item 3 and section 9.1 package M1, first useful finding on
framework agents). Implemented in `adapters/boundaries/inprocess/` (the hooks), `adapters/discovery/infer/src/inprocess.rs`
(the tool binding), `adapters/boundaries/gateway/src/hgw.rs` and `double/recording.rs` (the in-process tool world),
`adapters/boundaries/gateway/src/model.rs` (two stand-in behaviours), `crates/geo-env/src/tools.rs` and
`crates/geo-host/src/explore.rs` (the report). Explanation [section 42](../Explanation.md#42-in-process-tools-of-framework-agents-17-october-2026);
limits in [Deferred D45](../Deferred.md#d45--in-process-tool-observation-limits-adr-0042). Gates: R4 (the observation
contract, cases in `qualification/cases/inprocess.toml`) and R11 (the live framework cells).

## Context

Agents built with the OpenAI Agents SDK (Python) or Mastra (TypeScript) onboard and explore with zero
configuration since 1 October (Explanation section 18), but they yield no findings: their tools are functions
inside the agent's own process (`@function_tool`, `createTool`), so no network call ever reaches the tool world
Geometer controls. Geometer saw these agents only at their model boundary. Most framework agents are like this, so
this is the next generality step (plan section 7, item 3).

Three things had to hold at once: Explore's existing decisions (hold a call, lose its reply after the effect, fail it
before the effect) must apply to an in-process call unchanged; the project's files must not be edited; and an
in-process call must never be presented as a confirmed effect when nothing independent of the agent saw the effect.

## Decision

1. **A hook inside the agent's process, installed by Geometer's own driver.** The generated framework image
   (`framework.Dockerfile`, which already runs the entry agent through a driver Geometer writes) carries a hook:
   `geo_inprocess.py` for the OpenAI Agents SDK, `geo-inprocess.mjs` for Mastra. The Python driver installs it before
   the project's agent module is imported, and it wraps every `FunctionTool` the SDK builds. The Node driver hands
   it the project's `Mastra` instance after loading, and it wraps the `execute` of every tool the registered agents
   and their delegates hold. The project's files are not changed. The hook is active only when `GEO_INPROCESS_URL`
   is set, which Geometer does in its sandbox.

2. **Each in-process call is an HTTP tool call to a tool binding of its own.** Inference writes a tool `in_process`
   (`inprocess = true`) on `inprocess.example`, answered by the recording double. It has one operation per tool,
   `POST /runs/{run}/tools/<name>`. Before the tool runs, the hook offers the call (tool, arguments, where the tool is
   defined) there. The controlled gateway holds it like any other tool call: same alternative ids, same fault
   classes, same quiescence, replay and findings. Nothing in the search, the rules or replay is specific to
   in-process tools.

3. **The hook is told which alternative was permitted.** A closed connection cannot tell a lost request from a lost
   reply. The hook is Geometer's code, so for an in-process binding the gateway answers it with
   `x-geo-inprocess-fault`:
   - `lost-request`: the hook fails the call before the tool runs.
   - `lost-reply`: the hook runs the tool, then fails the call as a timeout. The effect happened; the agent is told
     the call timed out.

   A synthetic failure takes the framework's own error path: on the tested SDK it is raised inside the SDK's invoker,
   so the tool's failure policy decides what the model sees ("Please try again"); on Mastra it is thrown from the
   tool. The hook's outcome reports (`/__geo/inprocess/...`) pass through the gateway unheld and are kept as
   observation-channel activity, never as agent actions.

4. **Effect identity: what the hook sees is never confirmed.** The hook reports what each call did: returned or
   raised, a digest and preview of the result, and, for the SDK, which fields of the run context (the state the SDK
   hands its tools) the call changed. The double keeps the call's effect `unknown`, or `committed` when the run
   context changed. The inferred contract has no receipt lookup, so every such receipt is `inferred`.
   `at_most_once_effect` therefore returns `unknown`, never `violated`, over these effects ("receipts are not
   independent evidence"). A tool whose code calls a service the tool world answers (a payments API) has that effect
   confirmed where it lands, by the service's own ledger, as before. Source identity is the tool's definition
   (`file:line`, from the SDK's wrapped function, or from inference for Mastra). Runtime identity is the run (one per
   process the hook registers), which is part of the intent key: two runs, each with a fresh run context, are never
   "the same request".

5. **Unsupported capture is rejected with a plain reason.** The hook registers each process with the framework and
   version, whether that version is one it was tested with, and its capture:
   - *exact*: the SDK invoker is kept;
   - *approximate*: another SDK shape is wrapped publicly and the failure text is the SDK default.

   It also lists every tool it could not wrap, with why: hosted tools, shell or computer tools, MCP servers' tools,
   Mastra tools built per request, and provider-defined tools. A version without the wrapped seam
   (`FunctionTool.on_invoke_tool`, `mastra.listAgents`) is refused, and nothing is wrapped. The explore report's
   `in_process` section and the check page say all of this in plain words.

6. **Two labelled stand-in behaviours.** The scripted stand-in:
   - calls a tool once more when its result says to try again (the SDK's own failure text; a timed-out tool), at
     most twice per conversation;
   - continues a tool tour on tools not used yet in the conversation (an agent handed the conversation to another
     agent).

   Both are model-double behaviour, not a claim about how a real model behaves.

7. **In-process calls run one at a time while observed.** The hook serializes calls in one process. This is a
   concurrency difference from production, and it is stated.

## Consequences

- An OpenAI Agents SDK or Mastra agent with no declarations now shows its own tool calls, each held and faultable.
  The findings Explore can confirm are those whose effect reaches a service the tool world answers. For the rest, the
  report says the tool ran twice for one request and that only the agent's process saw what it changed.
- The live evidence (qualification case `R11-inprocess-live`) covers four cells:
  - two owned fixtures, written with the real frameworks, that call a payments service: a duplicate
    refund after an in-process lost reply (violated on the payments double's own receipts and replayed; a candidate
    until a person accepts the rule and checks it in CI, then a confirmed failure of `geo ci`), and an idempotent store credit as the valid
    negative control;
  - two independent agents (openai/openai-cs-agents-demo and mastra-ai/template-customer-refund-agent): their tools
    are observed and controlled, and their effects stay unconfirmed. The independent agents give no confirmed
    violation; the report says why.
- Tested versions: openai-agents 0.24.0, @mastra/core 1.67.0. Other versions are reported as untested.
- A framework agent that ships its own Dockerfile is not hooked (its image is the project's own). That case, and
  frameworks other than these two, are Deferred D45.

## Reconsider when

- A framework changes the wrapped seam (the SDK's `FunctionTool` invoker, Mastra's `Tool.execute` or
  `listAgents`/`listTools`). The tested-version list and the contract tests (`tools/inprocess_shims.py`) show it.
- A tool's effect can be read independently inside the sandbox, for example from a SQLite file that the host reads
  after the trial. Such an effect could then be confirmed without trusting the agent's process.
- Users run framework agents from their own Dockerfiles. The hook would then have to be injected into a derived
  image (`sitecustomize`, `NODE_OPTIONS=--import`).
