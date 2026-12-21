# ADR-0057: Retiring the old-market packs and the R11/R12 corpus harness

Status: **accepted (3 November 2026; part B applied 4 November 2026).**

- **Part A, the commerce and CRM/ERP packs: accepted and implemented** on branch `cleanup-retire`. Supersedes ADR-0053
  slice M4 (the rest of ADR-0053 stands).
- **Part B, the R11/R12 corpus harness: accepted and applied (4 November 2026).** The owner chose on 3 November to
  retire the R11/R12 corpus harness. The repository had no recorded way to retire a required case, so this ADR sets
  one (below) and the retirement follows it. It was first written as a proposal on branch
  `cleanup-retire-harness-proposal` (commit `ac3a223f`) and applied to main unchanged.

Paths are from the monorepo root. The owner's decisions are in the workspace
[implementation plan](../../../docs/plans/implementation-plan.md) section 11, row "Old-engine features". The owner's
standing rule: "As you add new code to monorepo, remove old redundant ones. I don't want code bloat."

## Context

- The plan of 3 November retires the four-markets pitch. The commerce pack (Shopify, Zendesk, Intercom) and the CRM/ERP
  pack (Salesforce, HubSpot, NetSuite) of ADR-0053 M4 served it. Nothing in the new plan (the Bookings pathway: Razorpay,
  WhatsApp, Google Calendar, a model API) uses them. The recording-double mechanism they sit on is reused by B1 to B3;
  only the provider breadth is old.
- The R11/R12 corpus harness measured whether zero-configuration onboarding generalises to independent repositories. The
  one-shot held-out run (ho5) did not show that it does, the six held-out repositories are spent, and the plan's release
  gate on open-source agent studies is superseded. The harness has no further use.
- The read-only redundancy audit of 3 November (at `8a201405`) listed both as candidates. Re-checking against the tree
  at `9286b513` changed the scope of both (below).

## Decision, part A: packs (implemented)

**Retired:** the six providers Shopify, Zendesk, Intercom, Salesforce, HubSpot and NetSuite.

- Removed: their dialects (`adapters/boundaries/gateway/src/double/dialects/*.json`) and the six arms in `dialect.rs`;
  their descriptions (`adapters/discovery/infer/descriptions/*.json`) and the six lines in `providers.rs`;
  `descriptions/packs/commerce.json` and `crm-erp.json` and their lines in `packs::all()`; the hubspot row of
  `PACKAGE_PROVIDERS`; the generators `tools/write_commerce_pack.py`, `write_crm_erp_pack.py` and `pack_common.py`; the
  tests that only ran them (`gateway/tests/pack_dialects.rs`, `infer/tests/packs_more.rs`,
  `geo-host/tests/packs_tool_world.rs`); the five user-docs passages and the `--pack` help text that named them.
- Size: 741 Rust lines, 534 Python lines and 3,182 lines of JSON data. The audit and the plan said "about 2k lines"; the
  difference is the next two bullets.

**Kept, and why** (each was in the audit's group):

- **The pack engine** (`packs.rs`: `register`, `by_name`, `selected`, `of_provider`, `seed_for`, the ledger diff).
  `geo mcp try`, `geo mcp twin`, `geo mcp record`, `geo mcp wrap`, the problem story's ledger diff and
  `mcp_servers.rs` all call it, and learned twins register as packs. The plan keeps MCP try/record.
- **The payments pack with Stripe and Adyen.** Stripe is the core double. The kept MCP wrap/try/record tests are built
  on an Adyen-shaped server (`apps/cli/tests/mcp_try_cli.rs` and its fixture, the tests in `geo-host/src/mcp_try.rs` and
  `mcp_world.rs`, and the Adyen test in `infer/tests/onboarding.rs`). Retiring Adyen would mean rewriting that family's
  tests, which is a different change from deleting an old market. `adyen_dialect.rs` and `write_payments_pack.py`,
  `write_adyen_description.py`, `write_stripe_description.py` stay.
- **The dialect mechanisms** in `dialect.rs` and `recording.rs` (see consequences).

No gate or required case depends on the retired data alone: the pack tests ran inside whole-crate `cargo test` runs of
other cases, so no case definition changes.

## Decision, part B: corpus harness (accepted)

**Retire** the tools that serve only R11/R12, the cases that run them, and the GCP runner's R12 modes:

| Item | Lines |
| --- | --- |
| `tools/r12_eval.py` 1,121, `r12_freeze.py` 188, `r12_case.py` 49, `test_r12.py` 166, `onboarding_parity.py` 408, `f_fidelity_run.py` 99, `r11_run.py` 157 | 2,188 |
| GCP runner: R12 development and held-out modes in `planner.py`, `qual.py`, `task.py`, `test_gcp.py`, `case_placement.toml`, `placement.py` | about 400 |
| Cases `R11-tls-onboarding-live`, `R12-onboarding-parity`, `R12-fidelity-live`, `R12-eval-harness` (all required) | 4 definitions; `r12.toml` goes |

**Not retired** (the audit listed them as part of the harness; they serve other gates):

- `tools/corpus.py` (135), `corpus_run.py` (53) and `authorized_run.py` (122) run required R0, R2, R3, R4 and R5 cases
  (`R0-corpus-pins`, `R2-independent-repos`, `R3-voting-app`, `R3-authorized-app`, `R4-authorized-gateway-parity`,
  `R5-voting-app`, `R5-authorized-app-workloads`).
- `tools/agent_corpus_run.py` (347) runs four R4/R5 cases that are not required. Candidate for a later retirement, with
  the agent corpus itself; not part of "R11/R12".
- `qualification/corpus/` (the corpus pins) and every evidence directory. `qualification/r12/` (budgets, controls,
  labels, freeze manifest, development and held-out reports) is kept as the record of the held-out run.
- The three R12 cases that are cargo test suites of onboarding and fidelity (`R12-onboarding-inference`,
  `R12-fidelity-unit`, `R12-onboarding-frameworks`), and R11's other three cases. They test engine code that stays.

**Why this is a proposal.** There is no convention for retiring a required case:

- No commit on main's first-parent history has ever removed a case from `required_cases`.
- `geo-qual` has six gate states (`not_started` to `released`) and no retired or descoped one; `GateStatus` denies unknown
  fields, so a new field is a `geo-qual` change.
- The gaps wording that exists ("registered but not yet in required_cases": the R1 assessment cases, the D1 cases,
  `R13-explore-performance`) is for cases that were never required.
- Removing a case definition while it is still listed makes `geo-qual check` fail ("required case ... is not declared").
  Deleting the harness alone would leave four required cases pointing at missing scripts.
- AGENTS.md: gate status changes only with evidence; documents cannot weaken a gate.

**The convention for retiring a required case** (accepted with part B):

1. A retired case leaves `required_cases` and the case files in one commit, with the code that only it ran.
2. The first line of the gate's `gaps` is a dated "Retired by owner decision" entry that names the cases, this ADR and
   where the evidence stays. The old gap prose that described the retired case stays as the record, marked as such.
3. Evidence directories stay. `geo-qual check` does not read evidence of undeclared cases, and `prune` keeps the latest
   run of every directory.
4. The gate's `status` is never edited by a retirement. R12 stays `implemented` (on purpose, as before). R11 stays
   `locally_verified` only through the evidence of its three remaining cases.
5. Workspace documents that describe a retired case (`qualification.md` describes R12 as "Independent repository trials
   and generality benchmark") say it was retired, with the date and this ADR.

## Consequences

- **Part A.** The ready-made simulated services are now the payments pack (Stripe and Adyen). Engine mechanisms that only the retired
  dialects used have no shipped user and no test: `body.unwrap`, `single`, `path_ignore`, `ids.numeric`, array error
  envelopes, `draw.scale` and `left_field`, `unmodified_since` concurrency tokens (conditional writes) and wildcard
  (`*.host`) provider hosts, and the tenant-host branch in `mcp_servers.rs::answered_by`. They are kept because learned
  twins and the B1 to B3 doubles may need them. [Deferred D72](../Deferred.md) records the leftover and the trigger.
  `exclusive_effects` across tools stays tested in `geo-rules`.
- **Part B.** About 2,600 lines of Python go; four required cases leave R11 and R12; R12 keeps its status
  string with three cargo-test cases; the GCP runner can no longer run an R12 evaluation. The four retired cases are the
  only required cases whose evidence could no longer be reproduced.
- **Requalification.** The deletions change inputs of required cases (the Guard and gateway crates, `geo-env`,
  `geo-evidence`, `geo-contracts`, `geo-host`, `apps/cli`, `adapters/discovery`, and the two R0 whole-tree cases). The
  owner's one whole-tree requalification at the end of the phase covers them. The list is in the work report.
- **Docs.** Explanation gets a section for part A. Deferred D72 is rewritten and D76 records part B.
  ADR-0053 and ADR-0023 point here. Workspace documents are not edited by this change; the R12 description in
  `qualification.md` and the plan needs an owner edit if part B is accepted.

## Source and evidence

Redundancy audit of 3 November 2026 (read-only, at `8a201405`), re-checked at `9286b513` with `git grep`; owner decisions
of 3 November in the implementation plan section 11. Built and tested locally; no qualification case was run for it and
`qualification/status.toml` is unchanged on `cleanup-retire`.

## Reconsideration triggers

- A new held-out evaluation is wanted: restore the harness from git history (the last commit that has it is the parent
  of the proposal commit) and write a new freeze.
- The B1 to B3 doubles land: remove any dialect mechanism listed under consequences that none of them uses.
