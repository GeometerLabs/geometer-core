# ADR-0040: Guard review authority and the policy lifecycle

Status: accepted, 17 October 2026 (plan package M4, gates R15 and R10). Implemented in
`adapters/boundaries/guard` (`authority.rs`, `review.rs`, the admin port, the engine and the store),
`contracts/schemas/core.toml` (the M4 block), `crates/geo-host/src/{guard.rs,decisions.rs,rules.rs}`, the `geo guard`
and `geo decisions` CLI, and the workspace Guard screen. Evidence:
[guard-review.toml](../../qualification/cases/guard-review.toml) (class `live_owned`). Explanation:
[section 40](../Explanation.md#40-guard-review-and-policy-lifecycle-m4). Limits:
[Deferred D43](../Deferred.md#d43--guard-review-and-policy-lifecycle-limits-m4). Builds on
[ADR-0020](0020-guard-runtime.md) (exact-call approvals) and [ADR-0039](0039-provider-qualified-guard-controls.md).

## Context

Approvals were authenticated (an admin credential on the admin port, or an HMAC-signed notification) but not
scoped: any admin could approve anything, there was no approver directory, no roles, limits or escalation; agent
credentials lived only in the config and the kill switch was per Guard; policy versions had no owner or effective
time; there were no exceptions; and the lifecycle steps of a rule (proposed, meaning accepted, CI check, production
binding) were one activation record, with publishing an assessment not recorded at all. The plan (9.3) asks for
authenticated approvers, scoped roles, no "any admin can approve anything" production default, policy owner,
effective time and expiry, authorized time-bounded exceptions, escalation, separately recorded decisions and a review
that shows actor, exact arguments, rule version, evidence freshness and expiry. Competitor ideas named in the brief:
per-agent short-lived, independently revocable credentials and a per-agent kill switch (Keycard, MintMCP, Payman).

## Decision

1. **Admins operate, approvers decide.** An approver directory in the Guard's store (roles and approvers, seeded
   from guard.toml `[[roles]]`/`[[approvers]]` and managed through the admin port). An admin credential alone never
   approves or grants an exception; with no approver, nobody can approve, and status says so. One token may be both.
2. **Roles are explicit coverage.** A role lists tenants, tools, operations and rules (`*` is any, an empty list is
   none) and an optional ceiling in the rule's own units (`amount_unit` says which; compared as exact decimals).
   Coverage is a necessary condition for every decision.
3. **Escalation changes who may act.** A held call is assigned to the covering role with the lowest ceiling; only
   that role's holders may act. After the role's `escalate_after_seconds` (run by the background pass, `review_tick`)
   the request moves to `escalates_to`, whose holders may then act too; coverage is still required, so escalation never
   widens authority. A role that escalates to an unknown role, or later than requests expire, is refused or reported;
   a request no role covers, or escalated to a role that does not cover it, is shown as stuck.
4. **Authority is checked again at use.** Inside the admission transaction the approver who approved must still be
   in the directory, not removed, and still hold a role covering the call: a removed approver, a narrowed role or a
   lowered limit makes an earlier approval unusable (this extends the exact-call binding: a changed call never uses an
   approval). Signed notifications go through the same authority check.
5. **Exceptions are narrow.** An approver whose role covers a rule may grant a time-bounded exception to it: only for
   argument-allowlist and call-bound-approval rules, bound to the rule's exact digest, naming at least one argument
   value (never a blanket waiver), optionally one agent, a limit within the granting role's limit, at most 7 days by
   default, recorded with approver and reason, revocable. It changes only that rule's evaluation (also in shadow, so the
   decision function stays one); intents, limits, tool-change holds, kill switches, unlisted-tool refusals and fail
   policies are decided elsewhere and never waived.
6. **Per-agent credentials and stop.** The Guard issues credentials for agents, admins and approvers (token shown
   once, stored as a hash, optional expiry on the Guard's clock, revocable one at a time, several valid at once so a
   credential is rotated without downtime). A per-agent stop refuses that agent's new calls before deciding and again in
   the admission transaction; it does not advance the global fencing generation, so other agents are not fenced.
7. **Policy owner and effective time.** `PolicyBundle.owner` and `effective_from_ms`; a rollout before the effective
   time is refused (no scheduler), and a Guard whose only policy is not yet effective does not start. Expiry stays
   `valid_until_ms` with the declared stale-state fail policy.
8. **Separate, recorded lifecycle decisions.** A `LifecycleDecision` record (host store) per step:
   `propose_rule` (once per digest, with the automated proposer named as such), `accept_meaning`, `activate_ci`,
   `deploy_production` and `publish_assessment` (the decision only; publishing is another stream's). Each carries the
   actor, the exact inputs, the rule digest, the evidence relied on and its age (unknown when unknown, never zero) and
   when it lapses. `rules::review`, Guard setup and `geo guard promote` write them; `geo decisions` lists and records.
9. **Production makes the confirming person a named approver.** `geo guard promote --confirm-production` writes an
   explicit role (this tool, its operations, every rule, this tenant, no amount limit) and approver entry for the local
   person, with their own credential file; the CLI and the workspace approve as that person. Another person's
   credential is shown once and never written to this home.
10. **The review queue** (`GET /admin/reviews`, `geo guard reviews`, the Guard screen) shows for every pending request:
    the agent, the exact (redacted) arguments and amount with its unit, the rule and its digest, the policy version and
    age, the request's expiry, the role it waits for, whether it escalated, why it is stuck, and whether the viewer may
    decide it.

## Consequences

- An upgraded enforce deployment without approvers can no longer approve until an approver is added (status and
  the review queue say so); approvals stored before the upgrade by an admin who is not an approver are not used.
- The single "Watch first" answer still advances a rule through accepted meaning and CI before watching (the activation
  order is linear in geo-rules); it now records each as its own decision and the question names all three. A separate
  confirmation per step was not added.
- Explore does not see exceptions: while one is active, "the same rule in both modes" holds for the rule, not for the
  rule with its exception.
- Chat and email remain optional channels: a signed notification is only accepted from an approver whose role covers
  the call; delivery is never authority.

## Reconsider when

An identity provider is required (OIDC/SAML approver identity instead of Guard-issued credentials); approvers need
quorum (two-person approval); exceptions are wanted in Explore; a reviewer asks for a separate confirmation of each
lifecycle step in the setup flow.
