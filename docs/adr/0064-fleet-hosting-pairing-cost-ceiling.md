# ADR-0064: Fleet after the owner's decisions of 9 November 2026: one badge fewer, builders on their own servers, a cost ceiling

Status: **accepted (9 November 2026); built and tested on this machine. Nothing is deployed, and nothing in `deploy/infrastructure`
was planned or applied (`terraform fmt -check` and `validate` only).** No qualification case was run and `qualification/status.toml`
is unchanged. Items left open are in [Deferred](../Deferred.md), D85. *The builders' price, left open in decision 2 below, was decided the same day:
[ADR-0067](0067-two-price-lists-one-source.md).*

## Context

The owner, 9 November 2026:

1. "Badges are for partners and builders, 'Second language' badge really doesn't matter to them."
2. "Maybe we should always let builders run their own infra and have different pricing for them. Partners run simple pre-made agents
   for which we have already calculated the cost to us."
3. The deploy bundle drops its continuous Litestream copy; its backup is the nightly, compressed, encrypted snapshot and a weekly
   restore drill from it (the agents repo's change, made separately).
4. "Ensure that our infra costs can never balloon and void us of a margin considering that our pricing is already low." Refined the
   same day after pricing research: a partner server is a fixed cost (an e2-medium in Mumbai with disk and address is about INR 3,450
   a month, about INR 138 a shop at 25 shops), so on a half-empty server a Basic shop's share passes half its price whatever the shop
   does. An alert that always fires is ignored.

Fleet already never meters a `self`-hosted deployment, and treats an agent someone else wrote (`pathway: "own-agent"`) as self-hosted
whatever its deployment says. A shop is given to an account (`shop_plans.partner_id`), and every account is a `partner` or a `builder`
(`partners.kind`, NOT NULL with a CHECK since schema 4; it is also the `role` in the sign-in token).

## Decision

**1. The Second language badge is removed, not hidden.** `BADGES` holds First shop live, Three shops live, Three months kept,
First report sent and Innovator; `SECOND_LANGUAGE_MIN_REPLIES` and its rule are gone. Schema 9 deletes any `badge_awards` or
`badge_corrections` row with the id `second-language`, so the account summary and `badge list` never read an id fleet no longer
knows (no fleet was ever hosted, so no real award exists). The heartbeat keeps `usage.replies_by_language`: the bundle sends it and
fleet's schema refuses a field it does not know, so dropping it would refuse the whole heartbeat. It is still kept in
`service_daily`; nothing reads it.

**2. Who may hold a shop follows whose server it runs on.** `KIND_FOR_HOSTING = { geometer: "partner", self: "builder" }`, applied
to a shop's billing hosting (`registry.hostingOf`: an own agent is `self`, any other shop is its deployment's), so an own agent is a
builder's wherever it runs. It is enforced where the pairing is made or changed, and nowhere else:

- `registry.setShopPlan`, the one writer of `shop_plans`: giving a plan, and moving a shop to someone else, by `shop plan` and
  `PUT /v1/shops/{deployment}/{agent}/plan`. The existing checks (deployment, partner, plan) come first.
- `registry.setDeployment`, which `deployment set` now calls: a change of `--hosting` is refused while a shop on the deployment (own
  agents excepted) is held by the other kind of account, in one transaction with the contact and founder copy, so nothing
  half-applies. The way through is said: take the shops off, change the hosting, give them to the right kind of account.

Each refusal says what is wrong and what to do, in the words the CLI prints and the API answers (400). There is no account without a
kind to treat specially, and no command changes a kind. **No price, price table or invoice amount changes:** a builder's shop is still
invoiced at the 7 Nov table's self-host share of the plan, and the builders' own price list waits for the owner's yes (since decided:
ADR-0067).

**3. One backup bucket.** `modules/backups` keeps only `snapshots` (still a one-entry `for_each` map, so the bucket's address and
the bucket are unchanged); the `stream` bucket, its `backup-stream` account and its IAM, the `backup-stream-hmac` secret and its
`stream-key.txt` file are gone. The snapshots bucket's lifecycle rule already deletes objects after `snapshot_retention_days` (45 by
default, at least 31: a backstop over the bundle's 30-day keep, and with a create-only account it is what actually deletes them); it
is kept as it is. The backup's operations are now about 20 a shop a night, about INR 7 a month for 25 shops (`docs/costs.md`).

**4. A cost ceiling, as two alerts to Geometer** (`src/ceiling.ts`, through the existing alert engine and notifiers), against
`cost_ceiling.percent` (50 by default) of plan prices. The share and the servers' monthly costs are in fleet's config, not the price
table, which is never edited after it is committed; nothing here is a price.

- **One shop's own costs** (`shop_cost_ceiling`): what grows with that shop's use so far this month, its AI and support minutes,
  against its plan's whole-month list price. Its share of the server (with the backups inside it in the price table) is fixed and left
  out; WhatsApp is passed on at cost and left out.
- **The whole server** (`server_cost_ceiling`): the server itself (`cost_ceiling.servers_inr[<deployment>]` a month, counted pro rata
  to today) plus its hosted shops' own costs, against the sum of their plan prices. The meter's per-shop server share is not used, so
  nothing is counted twice. This is where an under-filled server shows; a hosted shop with no plan adds cost and no price.
- **Unknown is never zero.** An unknown cost is named; "at least" when what is known is already over; "not known" is an alert of its
  own when what is known is under: a missing rate, plan price or server cost at once, a shop's AI only once it did work on a day before
  yesterday with no cost counts all month (so the month's first counts, on their way after midnight on the 1st, are not an alert).
- **Geometer's own.** The two rules are `GEOMETER_ONLY_RULES`: their alerts go to the founder contact (whatever a deployment's founder
  copy says) and Geometer's own WhatsApp numbers, never the deployment's contact or a partner, and they are not counted in a shop's
  daily incidents. Each alert's first line says which of the two it is. They recover on the 1st, and the text says that is the new
  month, not a fix.
- If the price table cannot be read, the ceiling's open alerts are left as they are and the reason is logged once; the other rules go on.
- The Terraform passes `partner_server_monthly_inr` (null by default) to fleet's config as the partner server's cost.

## Consequences

- One heartbeat field is accepted and stored with no reader. It costs four integers per shop per day.
- `partner add` makes a `partner` and `deployment add` a `self` server by default, so a partner's shop needs `--hosting geometer` on its
  deployment, and the defaults alone now lead to a refusal that says so.
- A partner server whose monthly cost is not set raises "Whole server's cost not known" as soon as it has a hosted shop, until it is set.
- A shop's restore point is the last nightly snapshot, up to about 24 hours old.
- The cost alerts read the cost meter on every 30-second pass, for Geometer-hosted deployments only.

## Reconsideration triggers

- A new badge that needs the replies by language: read them from `service_daily`, which still has them.
- The owner decides the builders' price list: a new dated price table, and the invoice reads it for `self`-hosted shops.
- A shop first reports `own-agent` after it was given to a partner (the pairing is checked when it is made, not on each heartbeat).
- The innovators' lower price matters to the margin: compare the ceiling with the fee actually invoiced rather than the list price.
- The bundle's snapshot job keeps listing and deleting, or its drill reads snapshots back from the bucket: the snapshots account needs
  read (and list) access, as fleet's own backup bucket has (D85).
