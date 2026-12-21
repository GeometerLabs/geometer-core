# ADR-0068: Health at a glance from fleet

Status: **accepted (9 November 2026); built and tested against fakes on this machine. Nothing was run against Firestore. The website does not show it yet.**
Items left open are in [Deferred](../Deferred.md), D89.

## Context

- The owner, 9 November: "for builder shops we can still have Fleet, so that they can monitor the basic stuff". Builders' servers already send
  fleet their heartbeat and get alerts from outside, inside the builder licence. Partners' shops do the same. What neither had was one place to see,
  per shop, whether it looks healthy.
- Fleet's account summary (`GET /v1/me`, the Firestore document `fleetSummary/{uid}`, ADR-0058) already exists and is rewritten whole.
- The owner's rule: infra cost must never balloon. Summary writes must not grow with heartbeat frequency.

## Decision

1. **A `shops` list in the account summary**, for builders and partners alike, one entry per shop the person has a plan row for
   (`apps/fleet/src/health.ts`): when fleet last heard from it (a local day), whether every Guard is ready, the last good backup and restore test
   (days and states), the open alerts (the rule's code, the day, and the fixed `what` and `try_first` sentences of `briefFor`), and one overall state.
2. **One overall state, from one function** (`healthState`): `waiting` (never heard), `silent` (quiet past `heartbeat_missing_after_s`, or left out of
   the latest heartbeat), `attention` (an alert is open, a Guard is not ready, a backup or restore test is overdue or failed), `incomplete` (nothing wrong
   but no Guard, no snapshot or no restore test yet), `ok`. `ok` needs every one of them confirmed. The website shows it and does not work it out again.
3. **Counts and states only.** Ids the person gave, local days, states, Guard counts, alert codes with fixed texts. A test fails on a field it does not
   know, and checks every alert text against `briefFor`.
4. **Reuse.** Alerts are the open rows of the existing incident table; the texts are `briefFor`; thresholds are the alert rules' own; the shop list is
   `shop_plans`. No second alert or state store.
5. **Writes follow the changes, not the heartbeats.** Times are days, so a heartbeat changes nothing in the summary. A table `summary_sent` (a new schema migration)
   keeps a digest of what was last written for each person. A check every 5 minutes (and the daily roll-up) writes a summary only when its digest differs,
   and holds a changed one back until 10 minutes have passed since that person's last write. `summaries write` and `account link` write regardless.
6. **No version field.** The new field is additive; a reader that does not know `shops` ignores it.

## Consequences

- Expected writes: about 30 a month per shop (the nightly backup day moves), plus 30 a month per person (the day turns), plus 2 per alert (open and
  recover). Never more than 6 an hour per person (4,464 a month), however often shops flap. Heartbeats add none.
- A person's summary can show a state up to 15 minutes late. The alert is not delayed.
- A document removed by hand from Firestore is not rewritten until something changes.

## Source and evidence

`apps/fleet/test/health.test.ts`: the state function over every case, each shop state, the field guard, one person's shops only, a day of heartbeats
with no writes, the minimum gap. Reconsideration triggers: Deferred D89.
