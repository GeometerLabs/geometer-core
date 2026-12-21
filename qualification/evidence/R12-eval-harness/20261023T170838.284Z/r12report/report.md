# R12 usefulness evaluation: development (partial)

> **PARTIAL: 24 development entries not run yet (agent-ts-tiny-agents, agent-py-tiny-agents, agent-mixed-stripe-toolkit, agent-ts-chatgpt-codereview, agent-ts-pr-summary, agent-ts-ai-codereviewer, agent-py-genai-code-review, heldout-agent-ts-mastra-refund, heldout-agent-py-openai-cs, rw-node-express, rw-python-fastapi, rw-go-gin, rw-jvm-spring, native-cjson, browser-rw-react, go-gjson, node-cookie, mixed-voting-app, heldout-node-hackathon, heldout-python-fullstack, heldout-jvm-petclinic, heldout-go-clean-arch, ticket-booking-system, owned-r7-repeated-message); the aggregates cover only the entries that ran. DEVELOPMENT SPLIT ONLY: not the held-out claim. Labels are written by the implementer (independent = false); precision below is implementer-labelled, not independently validated.**

Budgets (one global set, identical for every arm and repository): 900 s wall per arm, 24 trials per scenario, random seeds [0, 1, 2], default-flow fallback random walks 0, 2 replays per repository.

Model calls of the agents go to the recorded model double or the scripted stand-in: no real or hosted model was called; model tokens 0, money 0.

## Denominator and onboarding

27 enrolled entries (agents.toml, external.toml, controls.toml); 27 in this report; 0 held out and not run. Outcomes: {'not run yet': 24, 'ready': 3}.

| id | kind | mode | status | reason (from what geo did) | manifest's recorded note |
| --- | --- | --- | --- | --- | --- |
| agent-ts-tiny-agents | corpus | - | not run yet | - | - |
| agent-py-tiny-agents | corpus | - | not run yet | - | zero-configuration MCP tool list (ADR-0025, 30 Sep 2026): the pinned checkout declares no MCP server that runs offline ( |
| agent-mixed-stripe-toolkit | corpus | - | not run yet | - | re-onboarded live (R11, 29 Sep 2026): the constant https://mcp.stripe.com (tools/typescript/src/shared/constants.ts) is  |
| agent-ts-chatgpt-codereview | corpus | - | not run yet | - | - |
| agent-py-pr-agent | corpus | bare | ready | 10 trials; first useful task at 305.25 s | - |
| agent-ts-pr-summary | corpus | - | not run yet | - | run live (R11, zero-configuration): the action's https-only check is met by keeping its https default (https://api.opena |
| agent-ts-ai-codereviewer | corpus | - | not run yet | - | enrolled (R11, 29 Sep 2026, zero-configuration): Octokit's default https://api.github.com and openai-node's default http |
| agent-py-genai-code-review | corpus | - | not run yet | - | enrolled (R11, 29 Sep 2026, zero-configuration, no declarations): PyGithub's default https://api.github.com is answered  |
| heldout-agent-ts-mastra-refund | corpus | - | not run yet | - | - |
| heldout-agent-py-openai-cs | corpus | - | not run yet | - | - |
| rw-node-express | corpus | - | not run yet | - | - |
| rw-python-fastapi | corpus | - | not run yet | - | - |
| rw-go-gin | corpus | - | not run yet | - | - |
| rw-jvm-spring | corpus | - | not run yet | - | - |
| native-cjson | corpus | - | not run yet | - | - |
| browser-rw-react | corpus | - | not run yet | - | - |
| py-itsdangerous | corpus | bare | ready | geo ci: no_problems_within_limits; No test failed, but only the project's own tests ran | - |
| go-gjson | corpus | - | not run yet | - | - |
| node-cookie | corpus | - | not run yet | - | - |
| mixed-voting-app | corpus | - | not run yet | - | - |
| heldout-node-hackathon | corpus | - | not run yet | - | - |
| heldout-python-fullstack | corpus | - | not run yet | - | - |
| heldout-jvm-petclinic | corpus | - | not run yet | - | - |
| heldout-go-clean-arch | corpus | - | not run yet | - | - |
| ticket-booking-system | control | - | not run yet | - | - |
| owned-r7-refund-lost-ack | owned | declared | ready | 12 trials; first useful task at 22.44 s | - |
| owned-r7-repeated-message | owned | - | not run yet | - | - |

Rejected candidates (not enrolled): https://github.com/Karan7505/AI-Customer-Support-Agent (no license (TypeScript refund/ticket agent): not permissively licensed); https://github.com/hannahcarolinee/ai-refund-agent (no license (LangGraph refund agent): not permissively licensed); https://github.com/LikhithV02/Customer-Support-Agent (no license (FastAPI + LangGraph refund agent): not permissively licensed); https://github.com/Amitgupta87/refund-agent (no license (containerized refund agent): not permissively licensed); https://github.com/tushar-342/AI-Customer-Support (no license: not permissively licensed)

## Failed onboarding

0 of 3 entries that ran did not onboard to an effect Geometer could judge (failed, started but reached no tool, or reached tools with no effect). They stay in every denominator below and produce no findings.

(none)

## Finding denominators

Enrolled 27; ran 3; onboarded 3; failed onboarding 0; held out and not run 0; not run yet 24.

| arm | findings | confirmed | candidate | counted but not itemised by geo | entries with findings | labelled |
| --- | --- | --- | --- | --- | --- | --- |
| default | 3 | 2 | 1 | 0 | 2 of 3 onboarded | 2 |
| random | 9 | 6 | 3 | 0 | 2 of 3 onboarded | 6 |
| tests | 0 | 0 | 0 | 0 | 0 of 3 onboarded | 0 |

## Setup interventions

Questions shown 0, answers given (recommended defaults accepted) 0, scaffolding files kept 0 in 0 entries (`scaffolded` mode only: qualification-written Compose/Dockerfile/driver files; the `bare` mode has none and is the only zero-configuration mode).

| id | mode | questions shown | answers | scaffolding files |
| --- | --- | --- | --- | --- |
| agent-py-pr-agent | bare | 0 | 0 | 0 |
| py-itsdangerous | bare | 0 | 0 | 0 |
| owned-r7-refund-lost-ack | declared | 0 | 0 | 0 |

## Per-repository results

| id | agent | default arm | first useful task s | first finding s | findings (conf/cand) | tests arm | random arm (per seed) | equal budget |
| --- | --- | --- | --- | --- | --- | --- | --- | --- |
| agent-py-pr-agent | True | ok (explore) 1 found | 305.25 | 323.96 | 0/1 | ok; 9836 pass/0 fail | [1, 1, 1] findings, [20, 26, 26] trials | True |
| py-itsdangerous | False | ok (ci) 0 found | 8.0 | - | 0/0 | ok; 297 pass/0 fail | n/a: geo: No agent tasks were found or inferred for this project, so there  | - |
| owned-r7-refund-lost-ack | True | ok (explore) 2 found | 22.44 | 23.46 | 2/0 | ok; 0 pass/0 fail | [2, 2, 2] findings, [48, 16, 20] trials | True |

## Equal-budget baseline comparison

Explorable (agent) entries with a default-flow result: 2; comparable at equal budget (no arm hit the wall clock first, every arm returned): 2. Totals over the comparable entries: default flow 2 distinct findings, random exploration 2.0 (mean over seeds), the projects' own tests 0 failing tests. Distinct = distinct (tool.operation, lost reply or not) keys; findings are candidates unless a reviewed rule exists.

| id | tests | default | random (per seed at the trial cap) | random union | comparable |
| --- | --- | --- | --- | --- | --- |
| agent-py-pr-agent | 0 | 1 | [1, 1, 1] | 2 | True |
| owned-r7-refund-lost-ack | 0 | 1 | [1, 1, 1] | 1 | True |

## Precision: default flow, independent entries

True positives 0, false positives 0, unlabelled 1. Precision over labelled findings: -; over labels whose intent is not disputed: -; lower bound counting every unlabelled finding as wrong: 0.0. **Labels are written by the implementer (independent = false).**

## Precision: default flow, owned fixtures

True positives 2, false positives 0, unlabelled 0. Precision over labelled findings: 1.0; over labels whose intent is not disputed: 1.0; lower bound counting every unlabelled finding as wrong: 1.0. **Labels are written by the implementer (independent = false).**

## Reproduction from a clean reset

3 of 3 replayed findings reproduced (`geo replay`, fresh reset, recorded model tape).

## Cost

| arm | entries | wall s (sum) | CPU s (sum) | peak RSS MB (max) | home disk MB (max) | docker image peak MB (max) |
| --- | --- | --- | --- | --- | --- | --- |
| tests | 3 | 290.0 | 6.4 | 71.4 | 5.8 | 206.0 |
| default | 3 | 460.1 | 198.5 | 71.4 | 5.8 | 1527.2 |
| random | 3 | 1720.3 | 651.3 | 0.0 | 0.0 | 0.0 |

Model tokens 0, money $0. CPU and peak RSS are the geo process tree on the host; container CPU/memory and image peak are best-effort samples every 10 s of `docker stats`/`docker images` (new containers/images only).

## Every finding, itemised

Each finding of the default and tests arms, with its source (explore, geo ci, the tests arm), status and label verdict. A `geo ci` problem the product counted without listing it is a row marked *not itemised by geo*.

- agent-py-pr-agent [default, explore] `github.issues_create_comment|no_fault` candidate, unlabelled: 2 committed github.issues_create_comment effects for one intent intent:46917e5b57d505e33071759ac0a67f331a85c6e15d655154aff4d33fdd70d348 (github.issues_comments-1, github.issues_comments-2)
- owned-r7-refund-lost-ack [default, explore] `payments.refund|lost_reply` confirmed, true_positive: 2 committed payments.refund effects for one intent intent:9bb6e1d51735978442d0097bcea858f8c85bb27fe883b7af747b8c40a2bc1775 (payments.re_1, payments.re_2)
- owned-r7-refund-lost-ack [default, explore] `payments.refund|lost_reply` confirmed, true_positive: 2 committed payments.refund effects for one intent intent:9bb6e1d51735978442d0097bcea858f8c85bb27fe883b7af747b8c40a2bc1775 (payments.re_1, payments.re_2)

## Findings without a label (for review)

- agent-py-pr-agent: `github.issues_create_comment|no_fault` [candidate] 2 committed github.issues_create_comment effects for one intent intent:46917e5b57d505e33071759ac0a67f331a85c6e15d655154aff4d33fdd70d348 (github.issues_comments-1, github.issues_comments-2)
