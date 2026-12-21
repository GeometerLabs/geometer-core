# ADR-0067: Two price lists from one source of truth, the builder licence per client business, and the AI cap in fleet

Status: **accepted (9 November 2026, the owner's decisions); built and tested in `apps/fleet` on this machine. Nothing is deployed.**
The agents repo's half (the canonical `prices/` folder, the panel, the sell guides and the bundle's side of the AI cap) is a separate
change. No qualification case was run and `qualification/status.toml` is unchanged. Items left open are in [Deferred](../Deferred.md), D87.

## Context

The owner, 9 November 2026:

1. "Remove the first-100 discount and half-price self-hosting from all places. Our things are already cheap. We have a set of prices for
   partners, another set for builders. That's it." Partners: Basic INR 149, Business 299, Operations 999 flat, extra messages INR 49 per
   1,000, WhatsApp and the recharge's payment fee at cost, and a model-spend cap of INR 15 per 1,000 messages. Builders: INR 149 per live
   client business a month, flat, for all its agents, with a fair-use line (5 agents, 25,000 guarded actions). The Innovator badge and the
   template vote stay.
2. "Have a single source of truth for pricing, like a json or env or something, so in future if we need to change, we can easily do so"
   (plan decision 33): one dated list, `agents/prices/<date>.json`, the only place a price is written; everything else reads it or a
   generated copy that a test compares with it; a change is a new dated file, never an edit.

Fleet had its own dated table (`apps/fleet/prices/<date>.json`, format `geometer-fleet-prices/1`) holding both prices and its own cost
estimates, with ids that overlapped the bundle's list but differed (`whatsapp.provider.gupshup.message` in rupees against the list's
`whatsapp.provider.gupshup` in dollars). Its invoice charged a builder's shop the 7 Nov table's self-host share of the plan, and when
that rate was missing it charged nothing (a `why` note and INR 0).

## Decision

**1. Fleet reads a byte-for-byte copy of the agents repo's lists, from 9 Nov 2026 on.** `npm run prices:sync` copies every list dated
`FIRST_SHARED_LIST` (2026-11-09) or later from `$GEOMETER_AGENTS/prices/` (default: the agents checkout beside the monorepo) into
`apps/fleet/prices/list/`, checking each with fleet's reader first. `test/prices-drift.test.ts` fails when the copy and the lists differ
and skips, saying why, when the agents checkout is not there. Fleet's loader reads the list's own format and turns dollar and euro
rates into micro-rupees with the list's exchange rate, rounded up once; a rate it cannot convert is left out (unknown, never zero).

**2. What is not a price stays in fleet, in a file of its own.** `apps/fleet/prices/costs/<date>.json` (format `geometer-fleet-costs/1`)
holds `server.share` and `support.minute`. A cost file may not set an id the list sets. For a month, fleet takes the newest list and the
newest cost file dated on or before its last day, **each on its own**, so a price change needs no new cost estimate and the reverse.

**3. Fleet's own 5 and 7 Nov tables are not split.** They stay as committed and still price their months; the lists take over from
9 Nov. Splitting them would have changed the bytes and hashes of tables that months were worked out with, for no gain.

**4. A builder pays the licence once per live client business.** `invoice.ts` groups a builder's shops (`self`-hosted, and every own
agent) by `shop_plans.business` (schema 10), a name given with `shop plan --business`; a shop with no name is a business of its own. A
business counts when at least one of its shops was live on 15 or more days (a day counts once). The fee is on its oldest shop's line,
and an unpaid licence holds back every shop of it. More agents than the fair-use line is a note, not a price. A partner's shop pays its
plan. The innovators' discount, its cap, the `innovator` fee basis and the self-host share of the plan are removed.

**5. No invoice on a missing licence price.** A counted builder business with no `licence.builder.fee` in the month's list makes
`invoiceFor` throw `InvoiceRefused` with a plain message; the command and the issue step pass it on, the route answers 409, and nothing
is issued. Refusing only when a counted builder business needs the price, rather than whenever the key is missing, keeps partners'
invoices working for months priced by fleet's old tables.

**6. The recharge's payment fee comes off what is paid.** credit = paid - ceil(paid x `recharge.payment-fee` / 10,000), stored when the
order is made and shown with the order. Razorpay takes its fee as a share of what is paid, so this is exactly at cost and the order is
the round amount the partner chose; adding the fee on top would need a gross-up to avoid falling short.

**7. Fleet decides the AI cap; the bundle obeys.** Fleet alone knows the extra messages bought, so it compares the month's model spend
with `ai.cap` x (allowance + bought) / 1,000 and answers `model: "off"` (and `warn: ai_cap`) until the month turns, the way it answers
`ai: "buttons"`. The partner is told once, by an `ai_cap` alert through the existing engine; it is a money rule, so it is not counted
as a shop incident. A builder's shop and an own agent are never capped.

## Consequences

- A price changes in one file in the agents repo, then `prices:sync`; fleet's tests fail until the copy matches.
- Every November month is now priced by the 9 Nov list: Basic's ceiling is INR 74.50, a recharge of INR 1,000 adds INR 976.40, and a
  hosted shop's server line uses INR 139.
- A builder with two agents for one client pays one licence only once someone names the business (D87).
- An older bundle ignores `model` and keeps its model until it is updated (D87).

## Reconsider when

The heartbeat can say which client business a shop serves, or carries Guard's count of checked calls; a third price list is wanted;
or the bundle can enforce the cap without fleet (for example when fleet is unreachable for long).

## Addendum (11 November 2026): the builder licence at INR 199, and fleet's own tables removed

The owner, 10 November 2026 (plan decision 36): the builder licence becomes ₹199 per live client business a month (from ₹149: "we
are providing many features to them anyways"); partners' prices are unchanged; fleet's old 5 and 7 Nov price tables are removed. The
decisions above stand except where this says otherwise.

- **The price.** The agents repo's list of 11 Nov (`prices/2026-11-11.json`, copied byte for byte to `apps/fleet/prices/list/`) changes
  only `licence.builder.fee`, to INR 199. A month takes the newest list dated on or before its last day, so it prices all of November
  2026. No invoice had been issued: no fleet is hosted, the Razorpay client has never been run against Razorpay, and an invoice is only
  issued after its month ends. The context's "INR 149 per live client business" is the decision of 9 Nov, kept as it was.
- **Decision 3 is reversed.** Fleet's tables of 5 and 7 Nov, the reader of their format (`geometer-fleet-prices/1`) and the old
  Gupshup id are removed; no month had been worked out or invoiced with them. A month that ended before the first list (2026-11-09)
  has nothing to price it, so fleet refuses it in plain words (`NoPriceForMonth`): the cost and invoice routes answer 409, issuing
  answers 400, the commands exit 2 and auto-issue logs it and goes on. It is never priced with a later list and never at INR 0. A list
  without `recharge.payment-fee` can no longer take a recharge (the fee was 0 only for the old tables).
- **Consequences.** "Every November month is now priced by the 9 Nov list" now reads "by the 11 Nov list"; its partners' numbers
  (Basic's ceiling, the recharge, the server line) are the same.
