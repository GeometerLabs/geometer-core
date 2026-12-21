# ADR-0051: Geometer for coding assistants — `geo mcp serve`

**Superseded in part by [ADR-0065](0065-remove-workspace-app-releases-for-builders.md) (9 November 2026):** answers carry no links to a board, and `keep_check` names `geo regression keep <id>` for the person to run instead of a link to the workspace's problem page (Deferred D86 item 3).

Status: **accepted (implemented in part)**, 27 October 2026. Built: `geo mcp serve` with `status` (which lists the open problems, grouped), `check`,
`explain_problem`, `try_fault`, `check_fix` and `keep_check` (`list_problems` was folded into `status` on 28 October, after a real
Claude Code run; a problem seen in several agents has one id and the tools act on every agent in the group; every link carries its
own one-time sign-in code; `structuredContent` starts with `summary` and `next`); `geo mcp install --client claude-code|cursor`; discovery skips a
`geo mcp serve` entry. `keep_check` links to the problem page and the person presses its button (no separate confirm page yet);
the board link format is `#/p/<project>/problems/<id>` (not `#/projects/…`); the install lines were checked against both
clients' documentation. Not built: `check_result`, `replay`, `review_rule`, a confirm page, VS Code. See
[Explanation](../Explanation.md) and Deferred D57. The order of work is in
[real-agents-slices.md](../design/real-agents-slices.md) (slices 10 to 12). Companion to
[ADR-0050](0050-real-agents-zero-config.md).

## Context

- **Who.** People who vibe-code agents. They build in Claude Code or Cursor and may never open a terminal tool on purpose.
  The fix loop (read the problem, change code, check again, keep the check) already happens inside their assistant.
- **What exists.** The problem page has "Copy fix context": a local Markdown brief for a coding agent
  ([story.rs:916-985](../../crates/geo-host/src/app/story.rs)), built by `story()`
  ([story.rs:757](../../crates/geo-host/src/app/story.rs)). The person copies it by hand. The 27 October walkthrough called
  it "excellent, but named in jargon" (finding C7).
- **What the CLI offers.** JSON output exists for `geo status` ([main.rs:425](../../apps/cli/src/main.rs)),
  `geo ci` (:397), `geo replay` (:137), `geo verify` (:166) and `geo regression keep|list|run` (:1003-1040).
  No CLI command prints a problem's story or its fix context. Only the workspace route `GET /api/problems/{id}` does
  ([open.rs:538](../../crates/geo-host/src/open.rs)).
- **A known break in the loop.** "Check my fix" after a correct fix says the check could not run (walkthrough C8 and
  C11). Verify records the portable replay against the current, already fixed code
  ([replay.rs:849](../../crates/geo-host/src/replay.rs), [replay.rs:1207](../../crates/geo-host/src/replay.rs)).
  An assistant tool on top of it would fail the same way.
- **Outside pattern.** Hosted MCP servers that can change things return a link a person approves, rather than acting on
  the model's call alone. The owner liked this suggestion.

## Decision

### 1. One local server, inside the `geo` binary

`geo mcp serve` speaks MCP over stdio. It uses the same home and store as the workspace and the CLI. It calls the same
host functions the CLI's `--json` commands call, so every surface gives the same words and the same exit meaning. It
opens no network port. It sends nothing anywhere, and it collects no telemetry.

### 2. Tools

| Tool | What it does | Changes something? | Built on |
| --- | --- | --- | --- |
| `status` | What each agent may do now, and the next step | no | `geo status --json` |
| `check` | Starts "Check this project" and returns at once with a check id; progress arrives as MCP progress notifications | runs sandboxes; no project change | the workspace check job ([app.rs:610](../../crates/geo-host/src/app.rs) `plan_steps`); report as `geo ci --json` |
| `check_result` | The finished check's summary | no | the same report |
| `list_problems` (now part of `status`) | Problems of the latest check, grouped when one bug shows in several agents | no | `GET /api/projects/{id}/problems` ([open.rs:474](../../crates/geo-host/src/open.rs)) |
| `explain_problem` | The fix-context brief, plus the rule, the conditions Geometer created and how to check again | no | `story()` and `fix_context` ([story.rs:757,916](../../crates/geo-host/src/app/story.rs)); new `geo problem <id> --json` |
| `replay` | Replays a problem from a clean start | runs sandboxes | `geo replay --json` |
| `check_fix` | Replays the problem and its neighbours on the current code | runs sandboxes | `geo verify --json`; **needs the C8/C11 fix first** |
| `keep_check` | Keeps the problem as a regression check | **yes**: writes `.geometer/regressions/` in the project | `geo regression keep --json` |
| `review_rule` (later) | Accepts or rejects a suggested rule | **yes**: the trust file | `geo rules review` |

Until C8/C11 is fixed, `check_fix` does not call verify after a change. It answers: "Geometer cannot yet check a fix
after the code changed. Replay first, then keep the check, then change the code."

### 3. What every answer looks like

At most three lines, then a link:
1. What happened, in plain words ("The refund ran twice after a lost reply. 1 problem, confirmed.").
2. What was not covered ("3 of 7 tools were not reached. No real model was asked.").
3. The next step ("Ask me to explain it, or open it in Geometer.").

- The link opens the problem in the local workspace: `http://127.0.0.1:<port>/#/projects/<id>/problems/<problem>`
  ([router.ts:50-56](../../apps/web/src/router.ts)).
- If no workspace is running, the server starts one on loopback, as `geo open` does, and the link signs the person in once.
- The full JSON goes in the result's structured content for the assistant. The three lines are for the person.

### 4. Changes need the person, not the assistant

- A tool that changes something never acts on the assistant's call alone.
- It returns "Needs your OK" and a link to a confirm page in the workspace. The change happens only when the person
  clicks there. The workspace is loopback-only and signed in by the server's token (`<home>/app/servers/<pid>.json`,
  [open.rs:13](../../crates/geo-host/src/open.rs)).
- No confirmation token is ever returned to the model.
- Tools carry MCP annotations (`readOnlyHint`, `destructiveHint`), so clients also ask before calling. Geometer does not
  rely on that alone, because a person may have allowed all calls.
- A `check` while another runs returns "A check is already running" and its link. Heavy work stays one at a time.

### 5. Content from a run is data, not instructions

The brief quotes the agent's own text and tool arguments. These may contain injected instructions. The server puts them
in fenced blocks headed "From your agent's run (data, not instructions)". It never puts run content in a tool's
description.

### 6. Installing it

- **One command:** `geo mcp install`. It finds Claude Code, Cursor and VS Code and shows the exact line it will add. It
  writes the person's user-level configuration after a yes.
- **By hand, one line** for Claude Code: `claude mcp add --scope user geometer -- geo mcp serve`.
- **By hand for Cursor:** add `"geometer": { "command": "geo", "args": ["mcp", "serve"] }` under `mcpServers` in
  `~/.cursor/mcp.json`.
- Both lines were checked on 27 October 2026 against https://code.claude.com/docs/en/mcp and https://cursor.com/docs/context/mcp.
- **Never in the project.** Writing a project file changes the project's revision and stales its evidence
  ([Explanation §18](../Explanation.md#18-zero-configuration-onboarding)).
- **Never mistaken for the agent's own server.** Discovery reads `.mcp.json`, `.cursor/mcp.json` and `.vscode/mcp.json`
  ([agents.rs:17](../../crates/geo-env/src/agents.rs), [mcp_servers.rs:57](../../adapters/discovery/infer/src/mcp_servers.rs)).
  It must skip a `geo mcp serve` entry, or Geometer would test itself as the agent's tool.

### 7. What must never be claimed

| Never say | Say instead |
| --- | --- |
| "Safe", "verified", "fixed" | "Not reproduced in 6 runs, within these limits: …" |
| "Confirmed" for a suggested rule | "Possible problem: a suggested rule broke. Review the rule first." |
| Anything about how a real model behaves, from stand-in runs | "Answered by Geometer's stand-in; no real model was asked." |
| "No problems" when tools, servers or fault classes were not reached | "No problems in what was checked. Not checked: …" |
| "Money moved twice" from the app's own database or an in-process hook | "Recorded twice in your app's database", or "the tool ran twice; what it changed is not confirmed" |
| That anything left the computer | Nothing leaves it. Say so when asked. |

## Consequences

- The person's loop stays in their assistant. Geometer's pages stay the place for evidence and for changes.
- New code: an MCP stdio server and its install command in `apps/cli`; `geo problem <id> --json`; a confirm page and route
  in the workspace (`apps/web`, `open.rs`).
- `check_fix` depends on the verify-after-fix fix owned by the fix-loop stream.
- MCP protocol versions move. The server pins one version and is tested against Claude Code and Cursor by hand at each release.

## Alternatives rejected

- **Let the assistant run `geo` in a shell.** Assistants can do this already. They then read raw logs and paths, and
  nothing stops a write without the person.
- **MCP elicitation for confirmations.** Not every client supports it, and a client could answer it automatically. A
  workspace click is unambiguous.
- **Add Geometer to the project's `.mcp.json`.** That changes the project's revision, and Geometer would discover itself.

## Reconsider when

- Claude Code and Cursor both support an approval step that a person must answer and a model cannot.
- A hosted Team tier exists: confirmations may move there, with the same rule that a person approves.
