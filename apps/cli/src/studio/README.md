# Geometer Studio: how it is built

`geo studio` opens a local page where a person designs a system that uses AI, sees all its rules and limits, and tests the design. It runs on
`127.0.0.1` only, in one program, with no account and no request to another server (a live model test is the one exception, and a person starts it).

Studio designs and checks. It does not run the system: Guard does that in your own code, with the `geometer.charter.yaml` that Studio writes.

## The idea on the board

A geometer draws lines. A project is a board with fields, and leaning lines between them. Data, AI, people and results are blocks in the fields.
A check stands **on a line**, and everything that crosses the line meets it. So a wire never needs to visit each check, and a line without a
check is easy to see. Straight blocks are fixed things (data, code, records). Round blocks act (AI, people).

The three outcomes are called **Goes ahead**, **Needs approval** and **Blocked** on the page. In files and answers their ids are `ahead`, `waits` and
`stopped`. A test counts risks: a risk is stopped, or it needs attention.

## The first minutes

An example opens with a walkthrough (`followStory({ tour: true })`): a card says what the system does, and then a point follows one case from block to
block. The view comes near each stop, and at a line the card names the checks. The last card offers a risk to look at, the rules, or the tools for
editing. A person first understands a system, and changes it after that.

The view belongs to the walkthrough while it runs, and to the person after it. When a person opens a block, the view comes near it, and goes back when
they close it. Names are never smaller than 13.5 pixels, at any zoom. The list of blocks folds away, and the parts below the board (tests, problems,
actions, models) open over it, so the drawing keeps its size.

## On a phone

A board needs a large screen. Below 760 pixels Studio shows `js/phone.js` instead: the system as one column in the order of a case, with each line as a
full band and its checks inside, the walkthrough as a card at the bottom, and pages for tests, problems and rules. A person can review everything there
and change rules and limits. To add, move or connect blocks, they open the project on a larger screen.

## The steps

| Step | What a person does | Done when |
|---|---|---|
| `rules` | Says what the system is for, who decides, and the rules for the whole project | Purpose, person, record and one rule in each place exist |
| `ai` | Puts in data, AI, checks and results, connects them, chooses models, runs the tests | An AI has something to read and a place for its result, each line has a check, every risk is resolved |
| `memory` | Answers one question, sets how long and for whom | The question has an answer, and a memory block exists if the answer is yes |
| `modules` | Answers questions that lead to Trust, Commerce, Markets, Quantum and plugins | Every question has an answer, and each yes has its block |
| `overview` | Reads all rules and limits in one place and saves | The project is saved with no open problem |

## Files

| File | What it holds |
|---|---|
| `../studio.rs` | The local web server and its addresses |
| `project.rs` | The project file, the catalogue, and how a project becomes a Charter |
| `review.rs` | The checks on a design: problems, tests, steps, totals, and the answer to "would this go ahead?" |
| `catalog.json` | Every block, control, test and question, in plain words. The one source for the server and the page |
| `samples/*.json` | The starter projects. The names, companies and numbers in them are made up |
| `index.html`, `studio.css`, `js/*.js`, `fonts/` | The page. No package, no build step, no outside request. A new file must also be named in `ASSETS` of `../studio.rs` |

## The project file, `geometer.project.json`

```json
{ "spec": "geometer.project/1", "id": "security-scanning", "name": "…", "about": "…", "purpose": "…",
  "charter": { "spec": "geometer.charter/1", "…": "the rules for the whole project, without those of the blocks" },
  "fields": ["Client systems", "AI works here", "People and results"],
  "lines": [{ "id": "before-ai", "name": "Before the AI", "x": 940 }],
  "blocks": [{ "id": "hide", "kind": "trust.hide", "title": "…", "note": "…", "x": 960, "y": 130, "line": "before-ai",
    "rules": { "ahead": [], "waits": [], "stopped": [] },
    "limits": [{ "id": "lines", "name": "…", "value": 100, "unit": "lines", "min": 1, "max": 100000 }],
    "choices": { "model": "ollama:qwen3" }, "off": ["one-client"] }],
  "wires": [{ "from": "code", "to": "scan-code", "carries": "Files" }],
  "answers": { "remember": true }, "story": ["logs", "first"], "cases": [{ "text": "…", "place": "waits" }] }
```

- `x` and `y` are the middle of a block. A line leans 9 degrees, like the logo: at height `y` it stands at `line.x + 0.1584 * (400 - y)`.
  `fields` has one name more than there are `lines`, from left to right.
- A block on a line has `line`. A check without a line can also stand between two wires.
- `title`, `note`, `rules`, `limits` and `choices` may be missing in a starter. The server fills them from the catalogue when it opens the project.
- `preset` (starters only) names a preset Charter of `demo.rs`, so that its rules are written once.
- `off` lists controls that a person switched off to see what happens.

## Addresses

Every answer is JSON unless noted. A request that changes something must have `Content-Type: application/json` and come from the page itself.

| Address | Meaning |
|---|---|
| `GET /`, `/studio.css`, `/js/<name>.js`, `/fonts/<name>.woff2` | The page |
| `GET /api/v1/catalog` | `catalog.json`, plus `starters` as `[{id, name, about, blocks, map}]`. `map` is the small drawing of the first screen: `{lines: [x], blocks: [{x, y, shape}]}` |
| `GET /api/v1/state` | `{project_dir, opened: "file" or "charter" or "starter" or "none" or "broken", open_error, files: {project, charter}, saved: bool, check: <check>, providers, model_summaries, recent_benchmarks, approvals}` |
| `POST /api/v1/project/open` | `{"starter": id}` or `{"new": {name, purpose, owner, reads: [kind], results: [kind]}}`. Returns the state |
| `POST /api/v1/project/check` | `{"project": …}`. Keeps it as the working copy and returns `<check>` |
| `POST /api/v1/project/save` | `{"project": …}`. Writes both files in the project folder. Returns the state. A file that Studio did not write is kept as `.bak` first. Rules that are not a valid Charter leave the old Charter file alone, and the answer says why |
| `POST /api/v1/project/charter` | `{"project": …, "yaml": …}`. Reads the rules from an edited Charter, returns `<check>` |
| `POST /api/v1/ask` | `{"action": text}`. Returns `{event, approvals}` |
| `POST /api/v1/approvals/decide` | `{id, bound_payload_hash, decision, note}`. A no needs a reason. Returns the state |
| `POST /api/v1/models/configure` | Stores a key or a price on this computer. The key is never sent back |
| `POST /api/v1/models/benchmark` | `{"spec": "ollama:qwen3", …}`. Asks the model the practice cases of the project. With `simulate_only` it calls nothing, and returns `{estimate: {cases, prompt_tokens, output_tokens, cost_usd_micros, price_known}}` |
| `GET /api/v1/report/review.html`, `/api/v1/report/bench.html` | Pages to print |

`<check>`:

```json
{ "project": {}, "charter": {}, "charter_yaml": "…", "charter_digest": "sha256:…", "charter_error": null,
  "problems": [{ "id": "line-empty:before-ai", "level": "fix", "text": "No check stands on the line “Before the AI”, so everything crosses it unchecked.", "block": null, "line": "before-ai", "wire": null, "add": "trust.hide" }],
  "tests": [{ "id": "secret", "title": "…", "story": "…", "status": "stopped", "at": "hide", "path": ["code", "scan-code", "findings"], "say": "…", "add": null }],
  "steps": [{ "id": "rules", "done": true, "todo": [{ "id": "purpose", "text": "Say what the system is for", "done": true }] }],
  "totals": { "ahead": 9, "waits": 8, "stopped": 11, "limits": 7, "blocks": 25 },
  "level": {} }
```

`level` of a problem is `fix` (the design has a hole) or `look` (worth a look). `status` of a test is `stopped`, `waits`, `no_way` (nothing
connects the two ends), or `through` (the problem reaches its goal). `path` ends at the last block before the check that stopped it.

## How a test decides

A test starts at every block that matches `from` and tries to reach every block that matches `to` (`source.*` is a kind with that start, `@agent` is
a shape), along the wires, in their direction. It is stopped by a block that has one of the controls in `stopped_by` and has not switched it off. Such
a block works when the path goes through it, and also when the path crosses the line that it stands on. If one path avoids every such block, the
problem gets through, and that path is shown. A path through blocks that stand on a line, from one side to the other, crosses that line too. The same input always gives the same answer. A test is left out when the project has no block for `from`,
`to` or `needs`. The answers of the person decide too: a test with `skip_if_no` is left out when that question has the answer no, and a test with
`only_if_yes` runs only after a yes. Nobody has to defend against a problem that their system cannot have.

This is a test of the design, and Studio says so beside every result (`twoTests` in `js/dock.js`): the design is tested here, the software is not tested
yet. A good result shows that a check is in the right place, not that the code behind it works. That is why the readiness level from Studio stops at G1.
The next step is `geo check` in the folder of the real agent, and the page shows that command.
