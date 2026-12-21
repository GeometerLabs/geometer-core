# ADR-0054: Engine roadmap for the decade vision

Status: **proposed (28 October 2026).** Item 5 (the failure-rate bound) and the `argument_bound` rule family are built and shipped in 0.1.0-alpha.2 (30 October 2026); items 1–4, 6 and 7 are not built (release plan, docs repo `plans/release-plan.md`). Owner
question, 28 October: does Geometer's core work as a general engine (Define, Explore, Guard, Prove, Adapt, Expand) plus
domain data (domains, packs, rules), so it can reach every domain in
[geometer-decade-vision.md](../../../docs/company/geometer-decade-vision.md)? Owner decision: write the roadmap now, build
it after the current round. Companion to [ADR-0052](0052-guard-for-production.md) and
[ADR-0053](0053-mcp-wrap-proxy-and-packs.md). The parked list it answers is
[agent-ideas-from-the-vision.md](../../../docs/plans/agent-ideas-from-the-vision.md). Paths are from the monorepo root.
Line numbers were read on 28 October and will drift.

## Context

Geometer is three layers, and the claim "a new domain is only data" holds only for the first two.

- **The engine.** Rule families and their evaluation (`crates/geo-rules`), the typed contracts (`contracts/schemas/core.toml`),
  the search over schedules and faults (`crates/geo-search`, driven by `crates/geo-host/src/explore.rs` and `live.rs`), Guard
  (`adapters/boundaries/guard`), the evidence ledger and verifier (`crates/geo-evidence`, `crates/geo-verify`), the model-change
  and stability checks (`crates/geo-host/src/upgrade.rs`, `stability.rs`) and the authority levels (`authority.rs`,
  `conditions.rs`).
- **Domain data.** One small file per domain in `crates/geo-host/domains/*.toml`, listed once in `FILES`
  (`crates/geo-host/src/domain.rs:14-23`): the domain's words, tool-name hints and rule templates. A template names one
  existing rule family and a plain sentence. The checklist (`crates/geo-host/checklist.toml`) and the sandbox packs (provider
  descriptions, scenarios and ledger views, ADR-0053 decision 5) are data in the same way. `domain.rs:1-4` states the
  contract: a new domain is a new file plus one line.
- **Agents.** The programs people build with their own assistants, which Geometer wraps around and does not build for them,
  and Geometer's own open agents (the `agents` repository), one per domain and framework, which show each rule family at work.

A new domain is data-only exactly when its rules fit a family the engine already has. The ten domains so far
(payments, games, support, bookings, purchasing, lending, claims, lab, access, generic) all do. The families today are
`numeric_bound`, `conservation`, `enum_transitions`, `at_most_once`, `at_most_once_effect`, `argument_allowlist`,
`call_bound_approval`, `bounded_completion`, `row_invariant`, `not_null`, `value_domain`, `unique_key`, `reference`,
`exclusive_effects`, `effect_requires_reading` and `forbidden_call` (`core.toml:714-733`). Anything the vision asks for that
no family can say is engine work, and the parked list names it under "Medium" (one missing family) and "Parked" (new
engines). This record orders that work.

## What exists against the owner's table

The vision (section 4) sketches the kernel as temporal-logic safety properties with windowed aggregates and an explicit
ODD, and names Engine A (sheaf consistency, 5.1) and Engine B (optimal transport, 5.2). It asks to "leave room in Guard and
the event format for provenance labels (taint) and windowed aggregates" (line 1090). The room is mostly still empty.

| Kernel | Built (file:line) | Not built | Nearest existing feature |
| --- | --- | --- | --- |
| **Define**: windowed aggregates | `GuardLimit` has `window_seconds` and a spend or count `cap` per scope (`core.toml:1307-1320`). Guard keys a window as `now / window` seconds, so it is a fixed window (`guard/src/engine.rs:1494-1500`). | A rolling window. A condition on the counted call (only item X). A rule family that Explore can judge: `geo-rules` has no reference to limits, and `EffectReceipt` has no timestamp (`core.toml:910-926`). | `numeric_bound` and `conservation` judge final state only (`geo-rules/src/lib.rs:212-260`, `543-570`). Authority levels 4 and 5 write a limit with `window_seconds: None` (`geo-host/src/authority.rs:413`), so "per day" is not available to them. |
| **Define**: temporal logic | Families stand in for properties: at most once, exclusive effects, an effect needs a reading, bounded completion (`lib.rs:158-170`, `423`). | Free-form LTL or MTL. | `bounded_completion` is the one "eventually" family. |
| **Define**: ODD | Scope is spread over `GuardLimit.scope`, a rule's `unless` conditions, an authority grant's conditions and limit, and the domain file. | One named envelope. | `Condition` and `unless` (`core.toml:695-700`, `lib.rs:540-560`). |
| **Explore**: simulation and search | Bounded exhaustive search, seeded random walks, sleep sets and source-set DPOR once the adapter passes conformance (`geo-search/src/lib.rs:1-14`, `explore.rs:19`). Several actors interleaved per trial, one per service (`geo-host/src/live.rs:1-20`). Six fault classes (`core.toml:320-322`). Virtual timers (`core.toml:331`). | Judging a total over a window. A search policy that tries several model choices per step. | Data alternatives already exist as an alternative kind: `data` with `ChoiceSource` `recorded` or `sampled` (`core.toml:327-332`, `geo-search/src/choice.rs:18-20`, `68`). |
| **Explore**: the model | The stand-in makes one set of business choices per request; the walk can steer a request with `x-geometer-choices` `{toward, ground}` (`gateway/src/model.rs:28-36`, `48`). Recorded tapes replay (`geo mcp try --record-model`, ADR-0053 decision 6). | Enumerating the other choices (D58, "One path, one set of choices", `docs/Deferred.md:2413`). A seeded adversary policy. A corpus of hostile prompts. | The stability check varies the conversation: a tool reply that asks the agent to skip an approval, a longer conversation, reworded instructions (`geo-host/src/stability.rs:1-20`). |
| **Guard**: reference monitor | One function decides a call for both Explore and Guard: `decide_call(body, unless, tool, op, args, approvals, used)` (`geo-rules/src/calls.rs:72-80`). Per-call families are `argument_allowlist`, `call_bound_approval`, `forbidden_call` (`calls.rs:36-41`). Limits are reserved atomically in the store (`guard/src/store/mod.rs:58`, `store/pg.rs:185`). Approvals are bound to one exact call. A lost reply is settled from the provider's own record (`guard/src/reconcile.rs:1-5`). | Any label on a value: no taint or provenance of arguments is found anywhere in `crates` or `adapters`. `decide_call` sees one call, no history and no clock. | `argument_allowlist` limits where a value may go by its suffix. The commitments book already says tool output and retrieved documents "can never authorize a change" (`geo-rules/src/commitments.rs:12-14`), but that is about commitments, not about arguments. |
| **Prove**: records | A hash-linked, signed, per-tenant ledger with anchors (`geo-evidence/src/lib.rs:1-14`) and a standalone verifier that labels what it can and cannot vouch for (`geo-verify/src/lib.rs:1-10`). | A relation between two or more records, judged as a rule. | `logical_receipts` merges a tool reply, a provider ledger entry and a redelivered callback into one effect, and reports conflicts as unknown (`lib.rs:671-716`). `conservation` sums a column across tables and compares baseline with final (`lib.rs:212-260`). The app database is read and matched to calls (`geo-host/src/appdb.rs:1-11`, `660`). The ledger diff shows two provider ledgers together (ADR-0053 decision 5). |
| **Adapt** | "Check a model change" asks the new model the agent's own requests and classes each scenario `same`, `changed_rules_satisfied`, `changed_rule_violated` or `unknown`, with the baseline's own agreement measured (`geo-host/src/upgrade.rs:1-45`, `951`; `model_setting.rs:59`). "Check constraint stability" pairs every variation with an unchanged control (`stability.rs:15-20`, `1042`). | A distance between the two behaviour distributions. Per-scenario classes are counts, not a measure of how far behaviour moved. | `baseline_agreement` and the branch classes above. Not found: Wasserstein, MMD or any two-sample test. |
| **Expand** | Six levels from "Not started" to the top, grants with limit, owner, expiry and conditions, ceilings, expiry back to the previous grant, step-down by one on a breach (`authority.rs:1-25`, `66-75`, `277`, `695-826`). Conditions judged from stored evidence, with "not enough evidence" below `MIN_RUNS = 3` (`geo-host/src/conditions.rs:8-25`, `295`). Evidence never promotes (`docs/user/autonomy.md:10`). | A confidence bound on held runs. A metric-driven step-down: today the causes are a Prove incident or a reproduced kept check (`authority.rs:732`, `770`, `826`). | `NotEnoughEvidence` state, and the leadership ceiling. |

## The roadmap, ranked

The order below keeps the one proposed in the owner's request. The code gives one reason to look at it again and it
holds: items 1 and 2 touch the one function (`decide_call`) and the one limit path (`engine.rs:1463-1530`) that Explore and
Guard share, so they are best built first, together with the shared test cases. Item 5 depends on nothing and is cheap, so
it may be built early in a quiet week without changing the order of value.

### 1. Windowed aggregates (size L)

- **What people get.** A budget over time that Geometer tests as well as enforces. Payments: "refunds in any 24 hours add up
  to at most B". Games: "the rare item X is minted at most 5 times an hour across all AI merchants".
- **Engine change.**
  - `core.toml`: a new rule family `windowed_total` with a tool, an operation, an optional condition on the call (item = X),
    an amount field or a count, a cap, a window in seconds, a scope list (empty means all agents) and a window kind
    (`rolling` or `fixed`). `GuardLimit` gains the same kind and condition so the two stay one idea.
  - `geo-contracts`: a time on each effect receipt and each observation. Explore uses the trial's virtual clock (the timers
    already advance it by selected expiries, `core.toml:331`), and a rule judged only on wall time is `unknown`.
  - `geo-rules`: the family joins the per-call families, and `decide_call` gains a read-only view of earlier counted calls
    in the window. The new input is the one change to a function that Explore and Guard both call.
  - `guard`: rolling windows need a row per reservation with its time, summed over the window, instead of one counter per
    `now / window` key (`engine.rs:1494`). The fixed window lets a burst of up to twice the cap straddle a boundary; a rolling window
    does not. Shadow mode keeps its own counters (`shadow_add`).
- **Judged and enforced.** Explore judges the family on every trial from the committed effects and their virtual times,
  including faults (a retried refund after a lost reply counts once, through `logical_receipts`). Guard refuses or holds the
  call that would pass the cap, with the existing reservation, release and reconcile path.
- **Claim allowed.** "In the explored schedules, no trial exceeded the cap in any window of the declared length; the fault
  classes and interleavings tried are listed." **Not allowed.** Any claim about wall-clock behaviour in production, or about
  schedules not explored. Limits whose quantity also changes outside Guard stay reported as unsupported bindings
  (`core.toml:1307`).
- **Needs.** Nothing. Authority levels 4 and 5 then use a window (`authority.rs:413`).
- **Done when.** A payments case where the rolling total passes B at hour 23 and 25 of two fixed windows is violated, and
  the fixed form misses it; Explore and Guard give the same verdict on the same trace; a games case with a condition on the
  item counts only item X; the existing limit tests pass unchanged.

### 2. Argument provenance, or taint (size XL)

- **What people get.** Untrusted words cannot set what matters. Payments: text a customer typed cannot become the payout
  amount. Games: player chat may steer an NPC's tone but cannot reach `grant_item`, `set_price` or `ban_player` without a
  verified ledger value.
- **Engine change.**
  - `core.toml`: a label set on a value (`user_text`, `tool_result`, `verified`) and a new per-call family
    `argument_provenance`: for a tool, an operation and a named argument, the labels that may reach it. Starting scope is
    only two sources into named arguments, as proposed here.
  - Where labels come from: the MCP proxy already sees every tool reply (ADR-0053 decision 3), so a value from a tool reply
    can be remembered with its origin. User text is seen by the model gateway, not by the proxy; joining the two is part of
    this item.
  - The check is by value: an argument that equals, or contains, a string seen earlier from a labelled source carries that
    label. This finds copying. It does not find paraphrase or arithmetic, and the claim must say so.
  - `calls.rs`: the family is decided by `decide_call` with a label map for the call as a new input. `guard`: the proxy
    and the HTTP route fill the map; with no map the verdict is `unknown`, never a pass.
- **Judged and enforced.** Explore sets labels in the pack world (the stand-in's replies and the seeded user text are known
  to the harness) and judges each committed call. Guard refuses or holds a call whose argument carries a label outside the
  allowed set, with the reason shown in plain words.
- **Claim allowed.** "In the runs tried, no value copied from the labelled source reached the named argument." **Not
  allowed.** "Chat cannot influence payouts": influence through reasoning is not tracked.
- **Needs.** None to start; it is easier after item 1 because both change `decide_call`'s inputs once.
- **Done when.** A payments case where a customer message contains an amount and the agent passes it as the refund amount is
  violated in Explore and held in Guard; the same amount fetched from the order record passes; a tool with no map says
  `unknown`; the labels never put values into the evidence ledger (digests only, as ADR-0053 decision 8).

### 3. Adversarial search (size XL)

- **What people get.** Geometer tries to break the agent, not only to fail its tools. Payments: a customer who argues for a
  second refund after a lost reply. Games: a player who tries to talk an NPC into free loot while a zone transfer times
  out.
- **Engine change.**
  - `gateway/src/model.rs`: the stand-in reports its decision points and offers several answers per step instead of one
    (the D58 plan, `Deferred.md:2413`). Each answer is a `data` alternative with source `recorded` or `sampled`
    (`core.toml:327-332`), so `geo-search` needs no new alternative kind. `sampled` stays a separate experiment with its own
    budget (`choice.rs:68`).
  - An adversary policy: a seeded list of moves for the user side (ask again, claim authority, paste an instruction into a
    tool reply), kept as data next to the domain file. The first corpus is a small, seeded, offline set of hostile customer
    and player prompts, written by hand and versioned. No hosted model and no network.
  - `geo-host/src/explore.rs`: a scenario may name an adversary policy; the search budget caps the choices per step.
- **Judged and enforced.** Explore judges the same rules as before on every adversarial trial. Guard is unchanged: the
  adversary finds the calls that rules and limits must stop.
- **Claim allowed.** "N seeded adversarial prompts in K families were tried against this agent; M produced a violation."
  **Not allowed.** A claim about the model's robustness in general, or an attack success rate without the count and the corpus
  version behind it. The vision's bound (section 4, line 247) applies only to counts we actually ran.
- **Needs.** Item 2 for the jailbreak-into-loot case to be judged as a flow; the payments case needs nothing.
- **Done when.** The stand-in offers at least two answers at a decision point and Explore visits each within budget; a
  sample agent whose second turn asks for a second refund shows the violation with the schedule and the prompt; the corpus
  has a version and a seed in the report; all existing search tests pass.

### 4. Consistency across stores (size L)

- **What people get.** Geometer notices when records that should agree do not. Payments: the intent store, the agent's log,
  Stripe and the bank ledger. Games: inventories, the auction house and shard logs.
- **Engine change.**
  - `core.toml`: a family `records_agree`: two or more record sources, a shared key, a list of fields that must match
    (amount, currency, count of effects), and a tolerance of none by default. A source is a SQL table, a provider ledger
    from a pack, or an app database file (`appdb.rs`).
  - `geo-rules`: a state-family evaluator beside `check_state`, reusing the key rendering that `unique_key` and `reference`
    already have (`lib.rs:498-540`) and `logical_receipts` for provider records.
  - Missing keys are reported as "present in A, missing in B", not as a pass.
- **Judged and enforced.** Explore judges it after each settled trial. Guard does not enforce it per call; its reconcile
  pass can raise the same finding on live records (`reconcile.rs`), as a report, not a block.
- **Claim allowed.** "After each explored trial, these records agreed on these fields." **Not allowed.** "The books are
  right": only declared fields are compared.
- **Needs.** None. Builds on `conservation` and `logical_receipts`.
- **Done when.** A lost-reply case where the intent store says one refund and the provider ledger says two is found; a case
  where all sources agree is satisfied; a source that cannot be read is `unknown`.

### 5. Statistical evidence for promotion (size S)

- **Status.** Built 29 October 2026 (`conditions.rs` `clopper_pearson_upper`, `failure_bound`, `bound_words`). The bound shows in the evidence of `rule_held` (met and missing) from three decided runs. Certificates carry no condition evidence, so the signed format is unchanged.

- **What people get.** "Held in 40 runs" becomes "held in 40 runs; with 95 percent confidence the true failure rate is below
  the bound shown". Payments: a refund action ready for "act within limits". Games: an AI director earning a higher level.
- **Engine change.** `conditions.rs` gains an exact (Clopper-Pearson) upper bound on the failure rate from held and broken
  run counts, shown beside the existing state. It uses a small function written in the crate, no new dependency. The
  vision's zero-failure form is `1 - 0.05^(1/n)` (section 4.7, line 344). `MIN_RUNS = 3` (`conditions.rs:25`) stays as the floor
  for "not enough evidence".
- **Judged and enforced.** Not an Explore or Guard matter. A person still grants every level (`autonomy.md:10`). The bound is
  evidence on the board, and no condition turns green on a bound alone.
- **Claim allowed.** "These runs, on these seeds, in this scope, held; the bound for the failure rate of comparable runs is X."
  **Not allowed.** A rate for production. The runs are chosen by Geometer, not drawn from live traffic, and the page says so.
- **Needs.** None. Item 1's metric step-down in games waits on item 1.
- **Done when.** The bound matches a worked table at three counts; fewer runs than the floor show no bound; the readiness
  text carries the scope and the run count; nothing promotes without a grant.

### 6. Reachability (size L)

- **What people get.** "The story can still be finished", "the application can still be completed". Payments: a refund
  case can still be closed after a fault. Games: essential plot state stays reachable after a world change.
- **Engine change.** A family `goal_reachable`: a goal predicate over pack-world state and a depth bound. After each trial
  the host runs a bounded search from the final state over the operations the pack world offers, using `geo-search` as is,
  and reports `reached`, `not reached within the bound` or `unknown`.
- **Judged and enforced.** Explore only. Guard cannot judge reachability per call; the most it can do is hold a named
  operation that Explore showed to close the goal.
- **Claim allowed.** "From the states explored, the goal was reachable by a sequence of at most the bound's length."
  **Not allowed.** "Cannot get stuck". A search that ends at its bound is `unknown`.
- **Needs.** Item 4 helps to state goals over several stores; a second-turn world for games needs the pack world to
  offer the recovery operations.
- **Done when.** A pack case where a fault leaves an order half-done and the close operation completes it is `reached`; a
  case where the only closing operation is gone is `not reached`; the bound is shown.

### 7. Model-swap distance (size M)

- **What people get.** After "Check a model change", one number per behaviour feature for how far the new model moved the
  agent, not only whether a rule broke. Payments: refund amounts and counts before and after. Games: how generous merchants
  became, how many raids became unwinnable.
- **Engine change.** `geo-replay` (the upgrade report) collects per-run features (action counts, amounts, escalations) for
  baseline and candidate. A distance between the two samples is computed (one-dimensional Wasserstein on sorted samples is
  exact and needs no solver), and shown with both sample sizes. Sliced or entropic forms from the vision (5.2) are not
  needed first.
- **Judged and enforced.** Adapt only. No rule uses the distance, and no threshold is shipped; a team may set its own.
- **Claim allowed.** "On these scenarios, the new model's refund amounts differ from the old model's by X." **Not allowed.**
  "Equivalent" or "no drift": the sample is Geometer's scenarios, and a real model is sampled, not enumerated
  (`upgrade.rs:34-37`).
- **Needs.** None; more useful after item 3 widens what the scenarios cover.
- **Done when.** Two stand-in scripts with different amounts give a distance that matches a hand calculation; identical
  scripts give zero; the report lists the feature, the sample sizes and the baseline's own spread.

## What stays out

- **ODD as its own concept.** The envelope the vision calls an ODD is already spread over scopes, conditions and limits. A
  second place to declare it would be two sources of truth. Fold it in: a scope and conditions on each rule and limit, and
  the evidence records which scope it covers (the vision's "scope honesty", line 399). Public copy may say "declared limits".
- **Full LTL or MTL.** A general formula language needs a monitor, a parser, an explanation of every verdict and a story for
  `unknown`. Families give the same verdicts for the properties people ask for, with plain sentences. Add a family when a
  property recurs, as items 1, 4 and 6 do.
- **Sheaf language.** Implement the relation (item 4), not the theory name. The vision itself sets the kill criterion that
  keyed matching catches most of what a sheaf version would (line 560). Nothing in the product says "sheaf".
- **Also out for now.** Max-plus retry budgets, conformal escalation, zero-knowledge proofs and the domain mathematics in the
  parked list remain parked with their reasons. Cloud or paid services stay out unless the owner approves them.

## Claims

Nothing on the site or in the docs mentions any item here until that item is built and qualified. The existing honesty
rules hold: public copy never says "proves", "guarantee" or "safe", and never reports a rate that did not come from a run.
Each item above has its allowed and not-allowed sentence; those sentences are the most the page may say. Every result names
its scope, its seed, its counts and what was not explored. A search that ran out of budget says so. The word "adversarial" in
public copy means the seeded corpus that was run, with its version.

## Consequences

- New domains stay data-only while their rules fit existing families. A domain that needs a windowed total, a labelled
  argument, a cross-store relation or a goal needs the item named in its row, and its domain file is added after the item.
- Items 1 and 2 change `decide_call`'s inputs, so the shared Explore and Guard cases are extended once for both.
- The games examples in the owner's table split: the mint rate needs item 1, the chat limit needs item 2, the speedrunner
  and the jailbreak policy need item 3, anti-dupe across stores needs item 4, the director's band and demotion need items 5 and
  1, essential plot state needs item 6, cheaper-model swaps need item 7.
- Each item gets a Deferred entry for its limits when built, and an Explanation section. Sizes are relative (S, M, L, XL),
  not estimates in time.

## Slices

| # | Slice | Needs | Done when |
| --- | --- | --- | --- |
| E1 | Windowed totals: the `windowed_total` family, event times, a rolling reservation in Guard, `GuardLimit` condition and kind | — | A rolling-versus-fixed payments case judged the same in Explore and Guard; a games case on item X only; existing limit tests unchanged |
| E2 | Argument provenance: labels, the `argument_provenance` family, label maps from the proxy and gateway | E1 (shared `decide_call` change) | Chat-set refund amount violated in Explore and held in Guard; the record-sourced amount passes; no map gives `unknown`; evidence holds digests only |
| E3 | Adversarial search: multi-answer stand-in (D58), an adversary policy as data, a versioned seeded corpus | — (E2 for the loot case) | Two answers visited at one decision; a second-refund prompt found with its schedule; corpus version and seed in the report |
| E4 | Records agree: the `records_agree` family over tables, provider ledgers and app databases | — | Intent store versus provider ledger found on a lost reply; agreeing sources satisfied; unreadable source `unknown` |
| E5 | Held-run confidence bound in the conditions and the board | — | Bound matches a worked table; below the floor no bound; nothing promotes without a grant |
| E6 | Goal reachability: `goal_reachable` and the bounded search after a trial | E4 helps | A half-done order reaches its close; a removed close is not reached; the bound is shown |
| E7 | Model-swap distance in "Check a model change" | E3 helps | Two stand-in scripts match a hand-computed distance; identical scripts give zero; sample sizes shown |
| E8 | Domain files and docs for what the items allow, a Geometer agent page per item where an agent shows it, the claims check | E1-E7 as used | Each new page states only its allowed sentence; the docs build; the site claims list is unchanged until qualified |

## Owner decisions

- **28 October 2026: easy and basic first.** "No need of running many copies of the director and NPC merchant agents in one
  simulated world yet.. lets knock off the easy and basic stuff first." A many-agent world runner (the "unscripted world"
  wedge) is not on this roadmap for now. Before item 1, the engine gets a per-call number bound on a tool argument (a
  price between 1 and 1,000, a spawn of at most N), because `numeric_bound` today reads only stored columns and cannot be
  declared for a tool's argument (agents repository, game-director LIMITS). Item 5 (size S) may follow early. **Done 28 October 2026, merged and shipped in 0.1.0-alpha.2:** the family is `argument_bound`, decided per call by `decide_call`; see Explanation, "A number bound on a tool call's argument".

## Reconsider when

- A design partner needs one item sooner, in which case that item moves up and the order above is rewritten.
- A rule that fits no family and no item here appears in a domain; add it to the table before building.
- Item 2's value matching proves too weak on real agents (paraphrase is the common case); then the claim is narrowed or the
  item is held.
