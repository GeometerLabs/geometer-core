# ADR-0061: Approval by several named people (B37)

Status: **accepted (8 November 2026); Guard's side built. Addendum of 12 November 2026 (the owner's decision): the identical
call after a no is refused for 24 hours instead of asking again ([below](#addendum-12-november-2026-the-identical-call-after-a-no-is-refused-the-owners-decision)).** B37 in the workspace
[implementation plan](../../../docs/plans/implementation-plan.md): approval rules by amount (one approver, or two of
three), the requester cannot approve their own request, each approver answers separately. The approvals relay in the
agents repository (`modules/approvals`) has not changed yet; the contract it needs is in [Deferred](../Deferred.md), D82.
Built and tested locally; no qualification case was run for it and `qualification/status.toml` is unchanged.

## Context

Guard holds a call above a `call_bound_approval` threshold until a person approves that exact call (ADR-0040, M4). Who
may approve is the approver directory: **roles** with what they cover and an amount ceiling (`max_amount`), and
**approvers** who hold roles. A held call goes to the covering role with the lowest ceiling, and escalation adds the next
role. One approver's answer decides it. The Bookings relay asks one person, the shop owner, on WhatsApp.

Committees, self-help groups, shops with a manager and companies with maker-checker rules need more:

- above some amount, two of three named people;
- the person who asked for the payment never approves it;
- each person answers on their own.

The amount tiers already exist as role ceilings. What was missing was a number of people per role, the requester, and a
record of each person's answer.

## Decision

1. **A role says how many different holders must approve: `approvals_needed`** (`[[roles]]` in `guard.toml`,
   `POST /admin/roles`, 1 to 20). Absent or 1 means one, as before, and is stored as absent. Amount tiers stay what they
   were: a request is assigned to the covering role with the lowest ceiling. So "one approver up to ₹5,000, two of the
   committee of three above it" is two roles:
   - `desk` with `max_amount = "500000"` and one holder;
   - `committee` with no ceiling, `approvals_needed = 2` and three holders.

   This extends the existing role model; there is no second approver model.
2. **A request keeps the number of the role it was assigned to** (`ApprovalRequest.approvals_needed`). Escalation adds
   people who may answer and never lowers the number. Changing a role's number affects later holds, not pending ones.
3. **Each answer is a vote** (`ApprovalRequest.votes`: approver, approve or deny, the role they answered under, when).
   - An approve that brings the count of *different* approvers to the number approves the request.
   - **Any one deny by an approver who may decide denies it.** For money that moves, a single objection by a named
     person is enough to stop it, and nothing waits on a third person to break a tie.
   - An approver answers a request once. A second answer is a 409 that says what they answered ("is already approved by
     asha"), in the words a single decision uses, so a client that retries after a lost reply reads it as recorded.

   Read and write happen in one transaction (`store::apply_vote`; SQLite immediate, Postgres `FOR UPDATE`).
4. **The requester is named by the agent: the `Geo-Requested-By` header**, holding approver ids separated by commas.
   - Guard records them on the hold (`requested_by`), strips the header before forwarding, and keeps it out of the
     call's digest.
   - Someone asking for the identical call while the hold is pending joins the same hold, as another requester.
   - None of them may approve or deny it (403). They are left out of `may_still_decide`, and an approval that rests on
     one of them is refused when it is used.
   - **This is the agent's word, and Guard enforces what it is told.** An agent that names nobody gets no exclusion, and
     a taken-over runtime can leave the header out. The runtime and the relay must send it for every call a person asked
     for; the relay also checks it against the case.
5. **The rules are checked again when the approval is used** (admission). Every approving voter must still:
   - be in the directory and not removed;
   - hold a role that covers the call;
   - not be a requester.

   There must also still be as many of them as the request needs. Single-owner approval is the same check with one
   person.
6. **The admin API.** Each approver answers with their own credential (`POST /admin/approvals/{id}/approve|deny`) or a
   signed notification (`POST /admin/notify`), as before.
   - The answer to a vote is the request: `state` stays `pending` until the rule is met, and `votes` lists the answers so
     far.
   - `GET /admin/reviews` adds `approvals_needed`, `approvals_given`, `votes`, `requested_by` and `may_still_decide` (the
     approvers who may answer it now, the same for every reader), but only on requests that need several approvals or
     name a requester.
7. **Evidence:** each vote is a `control:approval_vote` entry. The final decision is the usual approval entry, and it now
   carries the votes.
8. **Single-owner approval is unchanged, byte for byte.** A role with no number and a call with no `Geo-Requested-By`
   produce a request whose encoding has none of the new fields, the same store writes (`decide`), the same answers and
   the same review keys.
9. **Storage:**
   - SQLite schema 7 adds three columns (`requested_by`, `needed`, `votes`). An older Guard refuses a store of schema 7.
   - Postgres migration 5 adds the same columns, add only. The oldest allowed writer stays `0.1.0-alpha.1`, so the
     earlier release keeps working on the shared store.

## Consequences

- **Upgrade every replica before any role asks for more than one approval.** A replica of an earlier release on a shared
  store does not know the number. It would approve a two-person request on one answer and use it. A new replica refuses
  to use such an approval (the recheck counts the votes), but an old replica on its own would not. The migration is add
  only so that a rolling upgrade still works; the rule is the price.
- "Done" labelled by its evidence (B37's second half) is a records concern in the agents repository. Guard carries what
  it knows:
  - who approved (`votes`);
  - who asked (`requested_by`);
  - for an uncertain call settled by hand, `confirmed_by = "operator:<admin id>"` (ADR-0060).
- The relay must change to ask several people (D82). Until it does, nothing changes for the Bookings and Fees templates,
  which declare one role with no number.

## Reconsider when

- A group wants "any two, but never two from the same household", or weights: that is more than a count.
- A deny should only stop a request once approval can no longer be reached (a majority rule).
- Requesters should be bound to something Guard can check itself (a signed request from the person's phone) instead of
  the agent's header.

## Addendum, 12 November 2026: the identical call after a no is refused (the owner's decision)

Status: **accepted (12 November 2026), on the owner's decision; built in Guard and in the agents repository's relay, runtime,
example agent and crash test.** Tests written, not run (the owner runs every test once, together).

### Context

After a person denies a held call, a builder's agent learns of it only by sending the same call again: Guard has no other way
to tell it. Until today Guard then opened a **new** request for the identical call, and the owner (or the committee) was asked
again minutes after saying no. The relay asks about every request it sees. An agent that polls by resending (as
`guard-for-pathways.md` told it to) turned one refusal into a stream of questions about the same money.

### Decision

10. **For 24 hours after a person denies a held call, the identical call is refused at once.** No new request is opened, so
    nobody is asked again.
    - "Identical" is the digest an approval is bound to: tenant, principal (the agent), tool, operation and every argument
      except the approval field.
    - The **policy is not part of it**, unlike an approval's binding. An approval is tied to the policy it was given under so
      that a new policy cannot carry an old yes. A no is about the call: a new policy (a changed opening hour, a price list)
      must not reopen a question the person answered.
    - The window starts at the decision (`decided_at_ms`) and ends 24 hours later (`DENIED_REPEAT_MS`), after which the
      identical call is held again under a new request.
11. **The refusal is readable, and the general code does not change.** HTTP 403 with `code: refused_by_policy`,
    `retry: no` and `reason_code: denied_by_approver`. The `detail` carries `approval` (the denied request), `status: "denied"`,
    `denied_at_ms` and `until_ms`. A client that does not read `reason_code` still never retries a 403.
    - The words never start with a rule id and never speak of running out, so the agents' runtime cannot read it as a rule's
      refusal or an expired approval.
    - A call that names the denied request in its approval field gets the same `reason_code`.
    - The decision is recorded as a refusal (`prevented`) that names the denied request.
12. **Only where a new request would be opened.** A request that is still pending is found first: someone asking for the
    identical call joins it, as before (B37). A usable approval is used, as before.
    - A changed call (another amount, another payment, another receipt, another agent) is another call: held and asked about
      as before.
    - A request that ran out unanswered is not a no: the identical call after it opens a new request.
    - Shadow mode makes no requests and is unchanged.
13. **Persisted, with no schema change.** A denied request is already kept in the store (`state = 'denied'`,
    `decided_at_ms`) and is never rewritten or pruned. One lookup was added to `GuardStore`, `denied_since`, on SQLite and on
    Postgres (where `approvals_lookup` covers tenant, principal and call). So the refusal holds across a restart and across
    replicas.

### Consequences

- A builder's agent can poll by resending and still learn of the no without the owner being asked again. The agents
  repository's relay, runtime, example agent, crash test and builder contract (`bundle/README.md`, "Bring your own agent")
  read `denied_by_approver` as the owner's no.
- **There is no undo of a mistaken no for 24 hours.** A person who denied by mistake cannot have the same call asked again
  until the day is up; the agent must send a changed call (for example another receipt), or a person at the server waits.
  This is in Deferred D94.
- A replica of an earlier release on a shared store still opens a new request after a no. The relay's own check (agents
  `modules/approvals/relay.ts`) does not ask the owner about a request for a refund with the same payment, amount and receipt
  as one they denied in the last 24 hours (all the relay sees of a refund), so the owner is not asked again either way.
  Upgrade every replica, as for decision 1.
- Tests: `tests/approvals.rs`, `a_call_a_person_denied_is_refused_for_a_day_without_asking_again`. It covers the reply, no
  new request, naming the denied request, a changed call, another agent, a new policy, a Guard started on the same store,
  and both ends of the 24 hours. Three older tests (two in `tests/approvals.rs`, one in `tests/compile.rs`) expected a new
  hold after a deny and now expect the refusal.

### Reconsider when

- An owner asks to undo a no: an admin route that marks a denied request as withdrawn (`POST /admin/approvals/{id}/reopen`)
  would end the refusal early.
- A shop wants a shorter or longer window: it becomes a bundle setting beside `approval_ttl_seconds`.
