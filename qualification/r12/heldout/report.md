# R12 usefulness evaluation: held out

> **HELD-OUT RUN (executed once after the freeze). Labels are written by the implementer (independent = false); precision below is implementer-labelled, not independently validated.**

Budgets (one global set, identical for every arm and repository): 900 s wall per arm, 24 trials per scenario, random seeds [0, 1, 2], default-flow fallback random walks 0, 2 replays per repository.

Model calls of the agents go to the recorded model double or the scripted stand-in: no real or hosted model was called; model tokens 0, money 0.

## Denominator and onboarding

27 enrolled entries (agents.toml, external.toml, controls.toml); 6 in this report; 0 held out and not run. Outcomes: {'other split: not in this report': 21, 'failed': 3, 'ready': 3}.

| id | kind | mode | status | reason (from what geo did) | manifest's recorded note |
| --- | --- | --- | --- | --- | --- |
| agent-ts-tiny-agents | corpus | - | other split: not in this report | - | - |
| agent-py-tiny-agents | corpus | - | other split: not in this report | - | zero-configuration MCP tool list (ADR-0025, 30 Sep 2026): the pinned checkout declares no MCP server that runs offline ( |
| agent-mixed-stripe-toolkit | corpus | - | other split: not in this report | - | re-onboarded live (R11, 29 Sep 2026): the constant https://mcp.stripe.com (tools/typescript/src/shared/constants.ts) is  |
| agent-ts-chatgpt-codereview | corpus | - | other split: not in this report | - | - |
| agent-py-pr-agent | corpus | - | other split: not in this report | - | - |
| agent-ts-pr-summary | corpus | - | other split: not in this report | - | run live (R11, zero-configuration): the action's https-only check is met by keeping its https default (https://api.opena |
| agent-ts-ai-codereviewer | corpus | - | other split: not in this report | - | enrolled (R11, 29 Sep 2026, zero-configuration): Octokit's default https://api.github.com and openai-node's default http |
| agent-py-genai-code-review | corpus | - | other split: not in this report | - | enrolled (R11, 29 Sep 2026, zero-configuration, no declarations): PyGithub's default https://api.github.com is answered  |
| heldout-agent-ts-mastra-refund | corpus | bare | failed | geo: No agent tasks were found or inferred for this project, so there is nothing to explore. If it is a service rather than an agent, `geo ci` runs its tests and exercises its API. | - |
| heldout-agent-py-openai-cs | corpus | bare | failed | geo: No agent tasks were found or inferred for this project, so there is nothing to explore. If it is a service rather than an agent, `geo ci` runs its tests and exercises its API. | - |
| rw-node-express | corpus | - | other split: not in this report | - | - |
| rw-python-fastapi | corpus | - | other split: not in this report | - | - |
| rw-go-gin | corpus | - | other split: not in this report | - | - |
| rw-jvm-spring | corpus | - | other split: not in this report | - | - |
| native-cjson | corpus | - | other split: not in this report | - | - |
| browser-rw-react | corpus | - | other split: not in this report | - | - |
| py-itsdangerous | corpus | - | other split: not in this report | - | - |
| go-gjson | corpus | - | other split: not in this report | - | - |
| node-cookie | corpus | - | other split: not in this report | - | - |
| mixed-voting-app | corpus | - | other split: not in this report | - | - |
| heldout-node-hackathon | corpus | bare | ready | geo ci: confirmed_failure; 1 problem found | - |
| heldout-python-fullstack | corpus | bare | ready | geo ci: confirmed_failure; 3 problems found | - |
| heldout-jvm-petclinic | corpus | bare | failed | geo ci: nothing_to_check: Nothing in this project could be checked yet; no test target found | - |
| heldout-go-clean-arch | corpus | bare | ready | geo ci: no_problems_within_limits; No problems found within these limits | - |
| ticket-booking-system | control | - | other split: not in this report | - | - |
| owned-r7-refund-lost-ack | owned | - | other split: not in this report | - | - |
| owned-r7-repeated-message | owned | - | other split: not in this report | - | - |

Rejected candidates (not enrolled): https://github.com/Karan7505/AI-Customer-Support-Agent (no license (TypeScript refund/ticket agent): not permissively licensed); https://github.com/hannahcarolinee/ai-refund-agent (no license (LangGraph refund agent): not permissively licensed); https://github.com/LikhithV02/Customer-Support-Agent (no license (FastAPI + LangGraph refund agent): not permissively licensed); https://github.com/Amitgupta87/refund-agent (no license (containerized refund agent): not permissively licensed); https://github.com/tushar-342/AI-Customer-Support (no license: not permissively licensed)

## Setup interventions

Questions shown 0, answers given (recommended defaults accepted) 0, scaffolding files kept 0 in 0 entries (`scaffolded` mode only: qualification-written Compose/Dockerfile/driver files; the `bare` mode has none and is the only zero-configuration mode).

| id | mode | questions shown | answers | scaffolding files |
| --- | --- | --- | --- | --- |
| heldout-agent-ts-mastra-refund | bare | 0 | 0 | 0 |
| heldout-agent-py-openai-cs | bare | 0 | 0 | 0 |
| heldout-node-hackathon | bare | 0 | 0 | 0 |
| heldout-python-fullstack | bare | 0 | 0 | 0 |
| heldout-jvm-petclinic | bare | 0 | 0 | 0 |
| heldout-go-clean-arch | bare | 0 | 0 | 0 |

## Per-repository results

| id | agent | default arm | first useful task s | first finding s | findings (conf/cand) | tests arm | random arm (per seed) | equal budget |
| --- | --- | --- | --- | --- | --- | --- | --- | --- |
| heldout-agent-ts-mastra-refund | True | refused (explore) 0 found | - | - | 0/0 | ok; 313 pass/0 fail | n/a: geo: No agent tasks were found or inferred for this project, so there  | False |
| heldout-agent-py-openai-cs | True | refused (explore) 0 found | - | - | 0/0 | ok; 0 pass/0 fail | n/a: geo: No agent tasks were found or inferred for this project, so there  | False |
| heldout-node-hackathon | False | ok (ci) 1 found | 25.0 | 25.0 | 1/0 | ok; 0 pass/1 fail | n/a: geo: No agent tasks were found or inferred for this project, so there  | - |
| heldout-python-fullstack | False | ok (ci) 0 found | 33.0 | - | 0/0 | ok; 0 pass/0 fail | n/a: geo: No agent tasks were found or inferred for this project, so there  | - |
| heldout-jvm-petclinic | False | ok (ci) 0 found | - | - | 0/0 | ok; 0 pass/0 fail | n/a: geo: No agent tasks were found or inferred for this project, so there  | - |
| heldout-go-clean-arch | False | ok (ci) 0 found | 40.0 | - | 0/0 | ok; 28 pass/0 fail | n/a: geo: No agent tasks were found or inferred for this project, so there  | - |

## Equal-budget baseline comparison

Explorable (agent) entries with a default-flow result: 2; comparable at equal budget (no arm hit the wall clock first, every arm returned): 0. Totals over the comparable entries: default flow 0 distinct findings, random exploration 0.0 (mean over seeds), the projects' own tests 0 failing tests. Distinct = distinct (tool.operation, lost reply or not) keys; findings are candidates unless a reviewed rule exists.

| id | tests | default | random (per seed at the trial cap) | random union | comparable |
| --- | --- | --- | --- | --- | --- |
| heldout-agent-ts-mastra-refund | 0 | 0 | - | - | False |
| heldout-agent-py-openai-cs | 0 | 0 | - | - | False |

## Precision: default flow, independent entries

True positives 0, false positives 0, unlabelled 1. Precision over labelled findings: -; over labels whose intent is not disputed: -; lower bound counting every unlabelled finding as wrong: 0.0. **Labels are written by the implementer (independent = false).**

## Precision: default flow, owned fixtures

True positives 0, false positives 0, unlabelled 0. Precision over labelled findings: -; over labels whose intent is not disputed: -; lower bound counting every unlabelled finding as wrong: -. **Labels are written by the implementer (independent = false).**

## Reproduction from a clean reset

0 of 0 replayed findings reproduced (`geo replay`, fresh reset, recorded model tape).

## Cost

| arm | entries | wall s (sum) | CPU s (sum) | peak RSS MB (max) | home disk MB (max) | docker image peak MB (max) |
| --- | --- | --- | --- | --- | --- | --- |
| tests | 6 | 534.1 | 11.7 | 45.7 | 4.5 | 1260.0 |
| default | 6 | 101.0 | 15.6 | 46.4 | 4.1 | 1260.0 |
| random | 6 | 10.0 | 3.7 | 0.0 | 0.0 | 0.0 |

Model tokens 0, money $0. CPU and peak RSS are the geo process tree on the host; container CPU/memory and image peak are best-effort samples every 10 s of `docker stats`/`docker images` (new containers/images only).

## Findings without a label (for review)

- heldout-node-hackathon: `ci:"before all" hook in "{root}"` [confirmed] Test "before all" hook in "{root}" failed
