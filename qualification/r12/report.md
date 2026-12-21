# R12 usefulness evaluation: development (partial)

> **PARTIAL: 1 development entry not run yet (ticket-booking-system); the aggregates cover only the entries that ran. DEVELOPMENT SPLIT ONLY: not the held-out claim. Labels are written by the implementer (independent = false); precision below is implementer-labelled, not independently validated.**

Budgets (one global set, identical for every arm and repository): 900 s wall per arm, 24 trials per scenario, random seeds [0, 1, 2], default-flow fallback random walks 0, 2 replays per repository.

Model calls of the agents go to the recorded model double or the scripted stand-in: no real or hosted model was called; model tokens 0, money 0.

## Denominator and onboarding

27 enrolled entries (agents.toml, external.toml, controls.toml); 21 in this report; 6 held out and not run. Outcomes: {'ran_no_effect': 3, 'ready': 16, 'started_no_tool_reached': 1, 'held out: not run': 6, 'not run yet': 1}.

| id | kind | mode | status | reason (from what geo did) | manifest's recorded note |
| --- | --- | --- | --- | --- | --- |
| agent-ts-tiny-agents | corpus | scaffolded | ran_no_effect | baseline completed and reached ['tools'] but committed no effect at a tool (a read-only path: nothing for a duplicate-effect rule to judge); trial ends: ['complete', 'complete'] | - |
| agent-py-tiny-agents | corpus | scaffolded | ran_no_effect | baseline completed and reached ['tools'] but committed no effect at a tool (a read-only path: nothing for a duplicate-effect rule to judge); trial ends: ['complete', 'complete'] | zero-configuration MCP tool list (ADR-0025, 30 Sep 2026): the pinned checkout declares no MCP server that runs offline ( |
| agent-mixed-stripe-toolkit | corpus | scaffolded | ran_no_effect | baseline completed and reached ['stripe'] but committed no effect at a tool (a read-only path: nothing for a duplicate-effect rule to judge); trial ends: ['complete', 'complete', 'complete', 'complete | re-onboarded live (R11, 29 Sep 2026): the constant https://mcp.stripe.com (tools/typescript/src/shared/constants.ts) is  |
| agent-ts-chatgpt-codereview | corpus | bare | ready | 29 trials; first useful task at 69.73 s | - |
| agent-py-pr-agent | corpus | bare | ready | 10 trials; first useful task at 242.37 s | - |
| agent-ts-pr-summary | corpus | bare | started_no_tool_reached | explore ran 2 trial(s) but none completed with an effect at a tool; trial ends: ['complete', 'complete'] | run live (R11, zero-configuration): the action's https-only check is met by keeping its https default (https://api.opena |
| agent-ts-ai-codereviewer | corpus | bare | ready | 6 trials; first useful task at 26.98 s | enrolled (R11, 29 Sep 2026, zero-configuration): Octokit's default https://api.github.com and openai-node's default http |
| agent-py-genai-code-review | corpus | bare | ready | 36 trials; first useful task at 65.43 s | enrolled (R11, 29 Sep 2026, zero-configuration, no declarations): PyGithub's default https://api.github.com is answered  |
| heldout-agent-ts-mastra-refund | corpus | - | held out: not run | - | - |
| heldout-agent-py-openai-cs | corpus | - | held out: not run | - | - |
| rw-node-express | corpus | bare | ready | geo ci: confirmed_failure; 1 problem found | - |
| rw-python-fastapi | corpus | bare | ready | geo ci: missing_evidence; Some checks could not reach a conclusion | - |
| rw-go-gin | corpus | bare | ready | geo ci: no_problems_within_limits; No problems found within these limits | - |
| rw-jvm-spring | corpus | bare | ready | geo ci: no_problems_within_limits; No problems found within these limits | - |
| native-cjson | corpus | bare | ready | geo ci: no_problems_within_limits; No problems found within these limits | - |
| browser-rw-react | corpus | bare | ready | geo ci: no_problems_within_limits; No problems found within these limits | - |
| py-itsdangerous | corpus | bare | ready | geo ci: no_problems_within_limits; No problems found within these limits | - |
| go-gjson | corpus | bare | ready | geo ci: no_problems_within_limits; No problems found within these limits | - |
| node-cookie | corpus | bare | ready | geo ci: no_problems_within_limits; No problems found within these limits | - |
| mixed-voting-app | corpus | bare | ready | geo ci: no_problems_within_limits; No problems found within these limits | - |
| heldout-node-hackathon | corpus | - | held out: not run | - | - |
| heldout-python-fullstack | corpus | - | held out: not run | - | - |
| heldout-jvm-petclinic | corpus | - | held out: not run | - | - |
| heldout-go-clean-arch | corpus | - | held out: not run | - | - |
| ticket-booking-system | control | - | not run yet | - | - |
| owned-r7-refund-lost-ack | owned | declared | ready | 12 trials; first useful task at 17.65 s | - |
| owned-r7-repeated-message | owned | bare | ready | 86 trials; first useful task at 16.24 s | - |

Rejected candidates (not enrolled): https://github.com/Karan7505/AI-Customer-Support-Agent (no license (TypeScript refund/ticket agent): not permissively licensed); https://github.com/hannahcarolinee/ai-refund-agent (no license (LangGraph refund agent): not permissively licensed); https://github.com/LikhithV02/Customer-Support-Agent (no license (FastAPI + LangGraph refund agent): not permissively licensed); https://github.com/Amitgupta87/refund-agent (no license (containerized refund agent): not permissively licensed); https://github.com/tushar-342/AI-Customer-Support (no license: not permissively licensed)

## Setup interventions

Questions shown 1, answers given (recommended defaults accepted) 1, scaffolding files kept 7 in 3 entries (`scaffolded` mode only: qualification-written Compose/Dockerfile/driver files; the `bare` mode has none and is the only zero-configuration mode).

| id | mode | questions shown | answers | scaffolding files |
| --- | --- | --- | --- | --- |
| agent-ts-tiny-agents | scaffolded | 0 | 0 | 2 |
| agent-py-tiny-agents | scaffolded | 0 | 0 | 2 |
| agent-mixed-stripe-toolkit | scaffolded | 1 | 1 | 3 |
| agent-ts-chatgpt-codereview | bare | 0 | 0 | 0 |
| agent-py-pr-agent | bare | 0 | 0 | 0 |
| agent-ts-pr-summary | bare | 0 | 0 | 0 |
| agent-ts-ai-codereviewer | bare | 0 | 0 | 0 |
| agent-py-genai-code-review | bare | 0 | 0 | 0 |
| rw-node-express | bare | 0 | 0 | 0 |
| rw-python-fastapi | bare | 0 | 0 | 0 |
| rw-go-gin | bare | 0 | 0 | 0 |
| rw-jvm-spring | bare | 0 | 0 | 0 |
| native-cjson | bare | 0 | 0 | 0 |
| browser-rw-react | bare | 0 | 0 | 0 |
| py-itsdangerous | bare | 0 | 0 | 0 |
| go-gjson | bare | 0 | 0 | 0 |
| node-cookie | bare | 0 | 0 | 0 |
| mixed-voting-app | bare | 0 | 0 | 0 |
| owned-r7-refund-lost-ack | declared | 0 | 0 | 0 |
| owned-r7-repeated-message | bare | 0 | 0 | 0 |

## Per-repository results

| id | agent | default arm | first useful task s | first finding s | findings (conf/cand) | tests arm | random arm (per seed) | equal budget |
| --- | --- | --- | --- | --- | --- | --- | --- | --- |
| agent-ts-tiny-agents | True | ok (explore) 0 found | - | - | 0/0 | ok; 0 pass/0 fail | [0, 0, 0] findings, [2, 2, 2] trials | True |
| agent-py-tiny-agents | True | ok (explore) 0 found | - | - | 0/0 | ok; 0 pass/0 fail | [0, 0, 0] findings, [2, 2, 2] trials | True |
| agent-mixed-stripe-toolkit | True | ok (explore) 0 found | - | - | 0/0 | ok; 24 pass/0 fail | [0, 0, 0] findings, [4, 4, 4] trials | True |
| agent-ts-chatgpt-codereview | True | ok (explore) 2 found | 69.73 | 73.49 | 0/2 | ok; 0 pass/0 fail | [2, 2, 2] findings, [38, 41, 46] trials | True |
| agent-py-pr-agent | True | ok (explore) 1 found | 242.37 | 257.16 | 0/1 | ok; 9836 pass/0 fail | [1, 1, 1] findings, [20, 26, 26] trials | True |
| agent-ts-pr-summary | True | ok (explore) 0 found | - | - | 0/0 | ok; 42 pass/0 fail | [0, 0, 0] findings, [2, 2, 2] trials | True |
| agent-ts-ai-codereviewer | True | ok (explore) 1 found | 26.98 | 28.84 | 0/1 | ok; 0 pass/0 fail | [1, 1, 1] findings, [19, 8, 8] trials | True |
| agent-py-genai-code-review | True | ok (explore) 2 found | 65.43 | 69.01 | 0/2 | ok; 284 pass/0 fail | [2, 2, 2] findings, [48, 48, 48] trials | True |
| rw-node-express | False | ok (ci) 0 found | 47.0 | - | 0/0 | ok; 0 pass/0 fail | n/a: geo: No agent tasks were found or inferred for this project, so there  | - |
| rw-python-fastapi | False | ok (ci) 0 found | 93.0 | - | 0/0 | ok; 0 pass/0 fail | n/a: geo: No agent tasks were found or inferred for this project, so there  | - |
| rw-go-gin | False | ok (ci) 0 found | 75.0 | - | 0/0 | ok; 61 pass/0 fail | n/a: geo: No agent tasks were found or inferred for this project, so there  | - |
| rw-jvm-spring | False | ok (ci) 0 found | 35.0 | - | 0/0 | ok; 68 pass/0 fail | n/a: geo: No agent tasks were found or inferred for this project, so there  | - |
| native-cjson | False | ok (ci) 0 found | 10.0 | - | 0/0 | ok; 19 pass/0 fail | n/a: geo: No agent tasks were found or inferred for this project, so there  | - |
| browser-rw-react | False | ok (ci) 0 found | 8.0 | - | 0/0 | ok; 0 pass/0 fail | n/a: geo: No agent tasks were found or inferred for this project, so there  | - |
| py-itsdangerous | False | ok (ci) 0 found | 5.0 | - | 0/0 | ok; 297 pass/0 fail | n/a: geo: No agent tasks were found or inferred for this project, so there  | - |
| go-gjson | False | ok (ci) 0 found | 34.0 | - | 0/0 | ok; 101 pass/0 fail | n/a: geo: No agent tasks were found or inferred for this project, so there  | - |
| node-cookie | False | ok (ci) 0 found | 11.0 | - | 0/0 | ok; 0 pass/0 fail | n/a: geo: No agent tasks were found or inferred for this project, so there  | - |
| mixed-voting-app | False | ok (ci) 0 found | 128.0 | - | 0/0 | ok; 0 pass/0 fail | n/a: geo: No agent tasks were found or inferred for this project, so there  | - |
| owned-r7-refund-lost-ack | True | ok (explore) 2 found | 17.65 | 18.49 | 2/0 | ok; 0 pass/0 fail | [2, 2, 2] findings, [48, 16, 20] trials | True |
| owned-r7-repeated-message | True | ok (explore) 2 found | 16.24 | 27.45 | 2/0 | ok; 0 pass/0 fail | [2, 2, 2] findings, [98, 98, 98] trials | True |

## Equal-budget baseline comparison

Explorable (agent) entries with a default-flow result: 10; comparable at equal budget (no arm hit the wall clock first, every arm returned): 10. Totals over the comparable entries: default flow 8 distinct findings, random exploration 6.67 (mean over seeds), the projects' own tests 0 failing tests. Distinct = distinct (tool.operation, lost reply or not) keys; findings are candidates unless a reviewed rule exists.

| id | tests | default | random (per seed at the trial cap) | random union | comparable |
| --- | --- | --- | --- | --- | --- |
| agent-ts-tiny-agents | 0 | 0 | [0, 0, 0] | 0 | True |
| agent-py-tiny-agents | 0 | 0 | [0, 0, 0] | 0 | True |
| agent-mixed-stripe-toolkit | 0 | 0 | [0, 0, 0] | 0 | True |
| agent-ts-chatgpt-codereview | 0 | 2 | [1, 1, 1] | 1 | True |
| agent-py-pr-agent | 0 | 1 | [1, 1, 1] | 2 | True |
| agent-ts-pr-summary | 0 | 0 | [0, 0, 0] | 0 | True |
| agent-ts-ai-codereviewer | 0 | 1 | [1, 1, 1] | 2 | True |
| agent-py-genai-code-review | 0 | 2 | [2, 1, 2] | 2 | True |
| owned-r7-refund-lost-ack | 0 | 1 | [1, 1, 1] | 1 | True |
| owned-r7-repeated-message | 0 | 1 | [1, 1, 1] | 1 | True |

## Precision: default flow, independent entries

True positives 0, false positives 0, unlabelled 6. Precision over labelled findings: -; over labels whose intent is not disputed: -; lower bound counting every unlabelled finding as wrong: 0.0. **Labels are written by the implementer (independent = false).**

## Precision: default flow, owned fixtures

True positives 4, false positives 0, unlabelled 0. Precision over labelled findings: 1.0; over labels whose intent is not disputed: 1.0; lower bound counting every unlabelled finding as wrong: 1.0. **Labels are written by the implementer (independent = false).**

## Reproduction from a clean reset

10 of 10 replayed findings reproduced (`geo replay`, fresh reset, recorded model tape).

## Cost

| arm | entries | wall s (sum) | CPU s (sum) | peak RSS MB (max) | home disk MB (max) | docker image peak MB (max) |
| --- | --- | --- | --- | --- | --- | --- |
| tests | 20 | 1142.0 | 23.8 | 52.3 | 5.8 | 1240.0 |
| default | 20 | 2068.1 | 333.7 | 71.8 | 9.5 | 5206.9 |
| random | 20 | 4578.5 | 1061.8 | 0.0 | 0.0 | 0.0 |

Model tokens 0, money $0. CPU and peak RSS are the geo process tree on the host; container CPU/memory and image peak are best-effort samples every 10 s of `docker stats`/`docker images` (new containers/images only).

## Findings without a label (for review)

- agent-ts-chatgpt-codereview: `github.pulls_create_review|lost_reply` [candidate] 2 committed github.pulls_create_review effects for one intent intent:52d30cde65ec7e412eb4baf389d5878653fc13cfc2628b93492cacc20d443db3 (github.pulls_reviews-1, github.pulls_reviews-2)
- agent-ts-chatgpt-codereview: `github.pulls_create_review|no_fault` [candidate] 2 committed github.pulls_create_review effects for one intent intent:52d30cde65ec7e412eb4baf389d5878653fc13cfc2628b93492cacc20d443db3 (github.pulls_reviews-1, github.pulls_reviews-2)
- agent-py-pr-agent: `github.issues_create_comment|no_fault` [candidate] 2 committed github.issues_create_comment effects for one intent intent:46917e5b57d505e33071759ac0a67f331a85c6e15d655154aff4d33fdd70d348 (github.issues_comments-1, github.issues_comments-2)
- agent-ts-ai-codereviewer: `github.pulls_create_review|no_fault` [candidate] 2 committed github.pulls_create_review effects for one intent intent:390e371f48071ec301be2fa11bfa2c06b6014e1afdba45b5fff75bb74431c748 (github.pulls_reviews-1, github.pulls_reviews-2)
- agent-py-genai-code-review: `github.issues_create_comment|lost_reply` [candidate] 2 committed github.issues_create_comment effects for one intent intent:833e466d9f622ba154610c434206a2392e2ffa867dad3f54d4c9160f67d43fb9 (github.issues_comments-1, github.issues_comments-2)
- agent-py-genai-code-review: `github.issues_create_comment|no_fault` [candidate] 2 committed github.issues_create_comment effects for one intent intent:833e466d9f622ba154610c434206a2392e2ffa867dad3f54d4c9160f67d43fb9 (github.issues_comments-1, github.issues_comments-2)
