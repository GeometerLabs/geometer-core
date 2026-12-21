# ADR-0025: Zero-configuration fidelity: content negotiation, schema-shaped model answers, sandbox MCP tool lists

Status: accepted, 30 September 2026 (stream F, after the R11 TLS cell; implemented 29-30 September). Implemented in
`adapters/boundaries/gateway/src/{double/recording.rs,model.rs,shape.rs}`,
`adapters/discovery/infer/src/{mcp_servers.rs,contracts.rs,providers.rs,lib.rs}` and
`tools/vendor_api_descriptions.py` (the vendored description), `crates/geo-env/src/tools.rs`,
`crates/geo-host/src/{infer.rs,app/readiness.rs}`. Evidence: the `R12-fidelity-*` cases in
[onboarding.toml](../../qualification/cases/onboarding.toml). Builds on
[ADR-0015](0015-recording-double-and-model-proposals.md) (the recording double and the
scripted model),
[ADR-0018](0018-zero-configuration-onboarding.md) (inference) and
[ADR-0022](0022-tls-tool-endpoints.md) (TLS endpoints).

## Context

After R11 an agent could reach the tool world with no declarations, but three things kept it from real effects.
A reviewer (villesau/ai-codereviewer) asks GitHub for a pull request diff with the
`application/vnd.github.v3.diff` media type and the double answered JSON, so it found no diff. It then asks
the model for JSON of a shape its prompt spells out, and the scripted stand-in answered prose, so nothing was
posted. And a generic MCP host (tiny-agents) asked one question for its tools because nothing ran the
project's own MCP server. The owner's requirement (ADR-0018) is that a person is asked only what cannot be
worked out.

## Decision

1. **Content negotiation is driven by the description.**
   - The vendored GitHub description ([github.json](../../adapters/discovery/infer/descriptions/github.json)) now
     records, per operation, the media types a success response declares (`media`) and those it only names in
     prose (`media_described`: "pass the appropriate media type to fetch diff and patch formats"), each as
     `json` or `text`. Provenance is unchanged (same commit and SHA-256); the trimming note says what was added.
   - Inference writes them to the operation (`media = {...}`, `text_from = "<sibling>"`) and nothing else in the
     product names a provider. The double compares the request's `Accept` header, after dropping
     parameters and vendor version segments (`.v3`), with the declared types by `q` then order; a declared
     `text` type ending `diff` or `patch` is served as text generated from the `filename` and `patch` of the
     named sibling operation's items (or the response's own `files`). Everything else stays JSON.
   - Rejected: a GitHub-specific `if` in the double; serving the diff from a string stored in a fixture (the files
     data is the one source, so the JSON and the diff cannot disagree).
2. **The model stand-in answers a declared JSON shape.**
   - When it would otherwise return its "I can only process structured refund tasks" text (or its
     after-tools text), a shape the request declares gets a deterministic answer of that shape: a
     `response_format` `json_schema`; a JSON Schema written in the prompt; an explicit JSON example in the
     prompt read tolerantly (`<placeholders>`, bare type names such as `boolean`, `//` comments, `...`).
     Schema types, enums, formats and bounds are followed; free text is `synthetic: <field>`; booleans in an
     example are `false`; one element per array.
   - It is labelled: the completion carries `system_fingerprint: geometer-stand-in-synthetic-fill` and
     `geometer_fill: {kind: synthetic, shape_from}`, and every reference to it says model-double fidelity,
     never model behaviour. It is a function of the request only, so it is seed-stable; scripts (R5), declared
     refund tasks, the tool tour and recorded tapes keep their precedence and semantics.
   - Rejected: filling `response_format: json_object` with `{}` when no shape is written anywhere (an agent
     that reads `{}` as "nothing to say" would post nothing, and the earlier prose made the same agents
     post a comment; an unshaped request keeps the old answer).
3. **MCP servers a project declares are classified, and only safe ones are run, in the sandbox.**
   - [mcp_servers.rs](../../adapters/discovery/infer/src/mcp_servers.rs) reads `servers`/`mcpServers` in JSON
     configuration (`agent.json`, `.mcp.json`, ...), in files the image creates (Dockerfile heredocs) and in
     source dictionaries, statically. A URL on a tool-world host is `simulated` (nothing to start); a stdio command
     that runs an interpreter on a script or module the project holds, with no credentials, is `run`; anything
     else is `refused` with the reason (a package launcher such as `npx`, `uvx` or `docker run` downloads what it
     runs; an external URL or an argument naming one; a credential-looking environment variable, header or flag;
     a program the project does not hold; a localhost server nothing says how to start).
   - A `run` server is started **only inside the agent's container of the baseline trial's environment**, which has no
     egress, by a shell probe that speaks the stdio transport (`initialize`, `initialized`, `tools/list`, bounded by
     `timeout`, output parsed). It never runs on the host. The probe is a sandbox exec, **not** a Geometer
     gateway: nothing crosses a gateway, so the listing is not observed or recorded as gateway traffic. The listing is stored with the baseline result, under
     the same key.
   - The listed tools and annotations become the operations of the project's MCP endpoint when the project has
     exactly one (source `mcp_tools_list`, `likely`); the question is suppressed only when a listing returned at
     least one tool. No declared server, or none that runs: the one question stays.
4. **Ask once.** An answer records the digest of the question as shown (id, wording, reason); a later revision
   whose question reads the same is never asked again, and an answer whose question now reads differently is set
   aside (reported as `stale_answers`) and the question is asked again.

## Consequences

- villesau/ai-codereviewer can reach a posted review with zero questions (Explanation §25 has the run).
- The stand-in fills a shape; it does not review. A "review" that reaches an effect says `synthetic:` in its text.
- A stdio server's own calls are not observed by the double; the listing gives contracts for the endpoint the
  project also reaches by URL. Which endpoint a listing belongs to is a rule (the project's only one), not a proof.
- The sandbox runs a project's program (an interpreter on its own script) with the agent's environment and no
  network. It is bounded (25 s), one process per declared server, and its output is parsed, never executed.
- The description's own text is used for the pull request diff (prose-named media types), so it is a labelled
  reading of prose, recorded in `media_described`.

## Reconsideration triggers

A second vendored provider with other text media types (`.raw`, `.html`, `.sha`); an enrolled agent whose prompt
declares its shape in a form the tolerant reader does not read; an MCP server that needs a start command the
project keeps only in a script or Compose service; any request to run declared servers with network access.
Limits are in [Deferred D28](../Deferred.md#d28--zero-configuration-fidelity-limits).
