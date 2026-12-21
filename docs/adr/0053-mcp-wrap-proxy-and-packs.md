# ADR-0053: `geo mcp wrap`, the MCP proxy and sandbox packs

Status: **accepted; slices M1 to M6 built, and M8 in the monorepo** (28 October 2026). **Superseded in part (3 November 2026): slice M4, the commerce and CRM/ERP packs, was retired and removed by [ADR-0057](0057-retire-old-market-packs-and-corpus-harness.md); the pack engine, the payments pack and every other slice stand.** M1: the shared relay crate, `geo mcp proxy` with pass and the guard hand-off, `wrap` / `unwrap` / `mode` / `tools`, the catalogue and classification, see-through in discovery, the bridge and the revision, `docs/user/mcp-wrap.md`. M2: the pack engine (dialect behaviour as data), the payments pack (Stripe, Adyen), one ledger per provider, the ledger diff (see Explanation, "Sandbox packs"). M4: the commerce pack (Shopify, Zendesk, Intercom) and the CRM/ERP pack (Salesforce, HubSpot, NetSuite) as data on the same engine, conditional writes (Salesforce `If-Unmodified-Since`), `exclusive_effects` across tools (see Explanation, "Sandbox packs: commerce and CRM/ERP"). M6: one `McpCall` evidence entry per `tools/call`, digests by default and values only with `[mcp] record_values`, guard mode tested end to end through the real proxy. M3: `geo mcp try` with the shared pack world, the lost-reply, lost-request and crash faults, the result on the combined ledger, the project card, `--record-model` with `geo mcp try keep` and `replay`; kept tries run in `geo ci` and `--record-model` reaches https providers (28 October; Deferred D64 lists what is left). M5: `geo mcp record` (MCP, and `--http` for a REST service), `geo mcp twin`, twins as pack data in the home selected by `--pack twin:<name>` in try, and in `geo check` (29 October: `geo check --pack twin:<name>`, or a twin learned from the project's own server where nothing else answers it; plan and report say "answered by a twin learned from N recorded calls on <date>"; a call outside the recording is "not simulated" and the check is couldn't-tell; REST and MCP-over-HTTP twins in the check's network; Deferred D66 lists what is left). M8 (monorepo part, 28 October): `packages/init` (`npx @geometer/init`, tested locally, not published), the plain wrap preview with `--json` for the full entry, one CI snippet (`geo ci --snippet github`, the hint after a kept check, the workspace button), the project page's "Wrap your MCP servers" card; the site's MCP section and Works-with rows are separate streams (Deferred D73). The site part of M8 shipped on geometer.dev with 0.1.0-alpha.2 (30 October 2026). M7 not built. Owner: "carefully implement them in full". Companion to
[ADR-0050](0050-real-agents-zero-config.md) (real agents), [ADR-0051](0051-geometer-for-coding-assistants.md)
(`geo mcp serve`) and [ADR-0052](0052-guard-for-production.md) (Guard). Packaging: everything here runs locally and is
free (docs repo `product/packaging.md`, owner decision 1).

## Context

- An agent's MCP client already lists every tool (`tools/list`, with JSON Schema and annotations) and sends every
  action as a structured `tools/call`. That boundary is the cheapest place to see, fault and hold actions without
  reading the agent's code.
- What exists:
  - **Explore.** The stdio bridge scripts relay MCP servers inside check images (`adapters/boundaries/inprocess/python/geo_mcp_bridge.py`, the Node twin, rewritten by `adapters/discovery/infer/src/mcp_bridge.rs`), with lost request and lost reply.
  - **The stand-in services.** The description-driven recording double has state, seeds and MCP tools mapped to operations (`adapters/boundaries/gateway/src/double/recording.rs`). Stripe is the only dialect (`double/stripe.rs`).
  - **Guard.** Shadow and enforce modes, MCP over HTTP, and the stdio relay `geo-guard mcp-stdio` (`adapters/boundaries/guard/src/stdio.rs`).
  - **Rules.** Annotations become effect classes (`infer/src/contracts.rs`). `at_most_once_effect` is suggested for effects with an intent key.
  - **Kept checks.** These are written to `.geometer/regressions/` and replayed by `geo ci`.
- What is missing:
  - a way to put Geometer between an agent and its MCP servers on the builder's own machine;
  - packs beyond Stripe;
  - recording real tool traffic;
  - a stale-read fault.
- `geo mcp serve` (ADR-0051) already gives coding assistants Geometer's own tools (status, check, explain_problem,
  try_fault, check_fix, keep_check). The outside notes' `geo_explore`, `geo_replay` and `geo_verify_fix` map to `check`,
  `try_fault` and `check_fix`. Nothing is rebuilt.

## Decisions

1. **`geo mcp wrap [<config>]` and `geo mcp unwrap`.**
   - **What wrap does.** It rewrites each server entry of an MCP config file to start `geo mcp proxy --name <n> [--pack <p>] -- <original command…>`, or `--url <original url>` for an HTTP server.
   - **Unwrap needs nothing else.** The entry alone is enough to restore it exactly: every original field is kept, under a `geometer` key or in the arguments after `--`. There is no backup file in the project.
   - **Preview and confirm.** Wrap shows a before/after preview of every entry and writes only after the person confirms (`--yes` for scripts). The write is atomic and keeps the file's other keys and its formatting where possible.
   - **Which files.** The config files that discovery already reads: `.mcp.json`, `mcp.json`, `.cursor/mcp.json`, `.vscode/mcp.json`, `claude_desktop_config.json`, `mcp_servers.json`, an `agent.json`, and any JSON with `mcpServers`, `servers` or `mcp_servers`.
   - **Servers defined in code** (OpenAI Agents SDK `MCPServerStdio`, Mastra `MCPClient`, LangChain adapters) are not rewritten. Wrap prints the one-line change to make by hand, and Works-with says so.
2. **A deliberate exception to "nothing is written into a project".** `wrap` is the second write after kept checks,
   and happens only when the person asks and confirms. ADR-0051 §6 still holds for `geo mcp install`.
   - **The revision does not change.** The project's revision hashes known MCP config files in their unwrapped form, so wrapping and unwrapping do not make earlier results out of date.
   - **Discovery, inference and the Explore bridge see through a wrapped entry.** They unwrap it first, then treat the original server exactly as before. Acceptance: wrap a sample, and `geo check` finds and bridges the same servers with the same plan.
3. **`geo mcp proxy`: one relay, four modes.**
   - **One relay.** The proxy reuses Guard's stdio relay, moved into a small shared crate both binaries use. No third relay is written, and the container bridge scripts stay for Explore inside images.
   - **Modes come from Geometer, not from the config.** Each project and server has a mode in the Geometer home (`<home>/mcp/modes.json`), set by `geo mcp try|guard|record|pass` and by the workspace. The active mode is printed once on stderr; stdout carries only JSON-RPC. Try and record expire back to pass on their own, after 30 and 10 minutes by default.
   - **pass** (default) relays every message unchanged. It keeps only the tool catalogue: names, schemas, annotations and the classification, in the home. It never keeps call arguments or results.
   - **try** answers tool calls from a pack. It never forwards a call to the real server, and starts it only if the pack does not cover the server's `tools/list`. It injects the chosen fault (Decision 6).
   - **guard** hands over to `geo-guard mcp-stdio` (HTTP servers: to Guard's MCP route). If Guard is not available it refuses with a JSON-RPC error and never falls back to pass.
   - **record** relays to the real server and records calls, with consent (Decision 7).
4. **Classification and starter rules.** From the catalogue:
   - each tool is classified as reading, changing or unknown. The classification reuses `contracts.rs` and the annotations, but annotations are only hints, so it also uses name and schema heuristics and the pack's own knowledge;
   - starter rules are suggested through the existing review flow (`geo rules review`, the board). These are `at_most_once_effect` for a changing tool with an intent key, plus the pack's own rules, in existing rule families only.
5. **Sandbox packs: stateful, description-driven, data not code.**
   - **What a pack is.** A pack is data: provider descriptions (the existing `Provider` format, extended), named scenarios (seeds), starter rules and ledger views. Pack data is compiled in, like the descriptions.
   - **Dialect behaviour becomes data.** This covers body encoding, the error envelope, idempotency (header, scope, expiry, the mismatch error), the list envelope, id prefixes, concurrency tokens (ETag / If-Match, a version field) and asynchronous outcomes (accepted now, settled later). Stripe's existing behaviour and tests stay identical.
   - **Packs:**
     - `payments`: Stripe and Adyen;
     - `commerce`: Shopify, Zendesk and Intercom (retired, ADR-0057);
     - `crm-erp`: Salesforce, HubSpot and NetSuite (retired, ADR-0057);
     - `sql-http`: the existing Postgres gateway and twins learned by record (Decision 7).
   - **Labelling.** Each provider is labelled "simulated, modelled on <provider>'s public docs" everywhere it appears. The definitions are written from public docs. A file is vendored only when its licence clearly allows it, and its source and licence are recorded.
   - **Reset and scenarios.** State is in memory and reset between trials by rebuilding it from the scenario seed (milliseconds; no measured number is published). Scenarios use existing faults and multi-actor interleaving only. "Two webhook workers" uses multi-actor workloads, never duplicate delivery (D31).
   - **The ledger diff.** It is part of the problem story, for example "2 refunds of 80.00 on an 80.00 charge".
6. **`geo mcp try`: a live try with the person's own agent and model, on one shared world.**
   - **The shared world.** MCP clients start one proxy process per server and may restart them, so the pack state lives in one loopback "pack world" per project. `geo mcp try` starts it, and every proxy in try mode talks to it. Verdicts are judged on that one combined ledger, so cross-provider scenarios work, such as store credit plus a card refund.
   - **Running the agent.** `geo mcp try -- <command that runs the agent>` runs the agent with the mode set. The person may also run the agent as usual.
   - **The fault.** It defaults to a lost reply on the first changing call, and can be chosen with `--fault` and `--tool`.
   - **What a try is.** A try is a live observation, not a deterministic replay. Its result says so. To keep a check, the person either:
     - runs the ordinary `geo check`, which controls the model and replays; or
     - opts in to `--record-model`, which routes the agent's model base URL through the gateway's existing model record mode (local only). The try then saves a model tape, and a deterministic kept check can be made from it.
   - **Real model calls stay on the person's side.** A try with the person's real model sends their prompts to their own provider under their own key, as their agent always does. Geometer's own tests use the stand-in. Live runs against real models or real provider test keys need the owner's approval.
7. **`geo mcp record` and twins.**
   - **Recording.** Record mode relays to the real server and appends each `tools/list` and `tools/call` (arguments and results) to `<home>/mcp/recordings/` on this computer only. Values that look like secrets are redacted. Recording asks first, shows what is kept, and stops after `--for` (default 10 minutes). `geo mcp record --http <base>` records REST traffic to an internal service through a local forward proxy.
   - **Twins.** `geo mcp twin <recording>` turns a recording into pack data. It infers resources from ids, reads from changes, which fields a change touches, and seeds from the records seen. The twin is labelled "learned from N recorded calls on <date>". Anything not recorded is answered "not simulated", never invented.
   - **Privacy.** The privacy page gets a row for recordings.
8. **Guard through the wrapper.** guard mode reuses Guard as it is: shadow or enforce comes from `guard.toml`. Guard's
   evidence gains one entry per MCP `tools/call`: the tool, the decision, and digests of the request and the reply.
   Values are recorded only when `guard.toml` opts in. This keeps "entries hold digests, not values".
9. **Onboarding.**
   - **`npx @geometer/init`.** A small Node package in `packages/init` with no dependencies. It finds `geo` (on the PATH or in the Mac app), or says how to install it. It downloads only after the person agrees, and only from Geometer's own release page. It then runs `geo mcp wrap` with a preview and suggests `geo mcp try`. It is built and tested locally. Publishing to npm and owning the `@geometer` scope are owner actions.
   - **After a kept check.** The CLI and the app offer the CI workflow from one source file (`docs/user/snippets/github-actions.yml`), which the docs also include.
   - **The app.** It offers "Wrap your MCP servers" when a config is found, and shows the ledger diff in the story.
10. **Claims.** Public copy never uses "zero-config", "90 seconds", "3 minutes", "battle-tested", "tamper-proof" or
    "auto-wraps", and never states an amount lost that did not come from a run. Measured times may be published as measurements, with
    the machine stated.

## Slices

| # | Slice | Needs | Done when |
| --- | --- | --- | --- |
| M1 | Shared relay crate; `geo mcp proxy` (pass, guard hand-off); `wrap` / `unwrap`; catalogue and classification; suggestions; see-through in discovery, bridge and revision | — | A sample wrapped and unwrapped byte-for-byte; the revision is unchanged; `geo check` on a wrapped sample gives the same plan; pass mode relays a real stdio server (`npx` test server) |
| M2 | The pack engine (dialect behaviour as data, Stripe moved onto it with no test changes); the payments pack (Stripe and Adyen), scenarios, starter rules, the ledger diff in the story | — | stripe-ai, wrapped and checked, shows a judged at-most-once verdict on the payments pack; all existing double tests pass |
| M3 | `geo mcp try` with the shared pack world, faults, the try result, opt-in model tape and the kept check from it | M1, M2 | A sample agent run under `geo mcp try` with the stand-in model shows the double refund and the ledger diff; with the tape, the kept check replays in `geo ci` |
| M4 (retired, ADR-0057) | The commerce and CRM/ERP packs as data | M2 | Each pack has a blueprint or study repo run end to end; one cross-provider scenario (store credit plus a card refund) judged |
| M5 | `geo mcp record` (MCP and `--http`) and `geo mcp twin` | M1, M2 | A recorded session of a local test service becomes a twin that answers a check; the privacy page row |
| M6 | Guard evidence per MCP call; guard mode through the wrapper | M1 | A wrapped server in guard mode holds a call above a limit in the stand-in; evidence verifies |
| M7 | The stale-read fault (a new fault class, a rule family for writing on a current version), and ETag behaviour in the CRM pack | M4 | The engine and search suites pass; the CRM scenario judged both ways |
| M8 | `packages/init`, the CI snippet, the app's wrap step, docs (`docs/user/mcp-wrap.md`, Works-with rows), the site's MCP section | M1–M3 | The docs build; a first run from `npx` (local tarball) to a try result on a sample |
