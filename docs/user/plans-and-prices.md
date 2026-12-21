---
slug: plans-and-prices
title: Plans and what Geometer charges
group: partners
description: Two price lists. Operators pay a plan for each live shop, with messages and AI included. Builders on their own servers pay one flat licence for each live client business.
lede: Geometer charges a plan for each live shop, or a flat licence for each live client business. Building, testing and the templates are free.
---
## plans | Operators: the plans

For Operators who run Geometer's templates on Geometer's servers. AI is included up to the plan's messages. WhatsApp is passed on at cost.

Table: Price to the Operator for each live shop a month, before GST
| Plan | Price | For | Messages included |
| --- | --- | --- | --- |
| Basic | {{plan.basic.fee}} | Bookings, reminders and prices held. No money moves | {{plan.basic.allowance}} |
| Business | {{plan.business.fee}} | Adds deposits, refunds, fee collection or order advances, with the owner's OK above the limit, and the monthly report. Up to two templates at one shop | {{plan.business.allowance}} |
| Operations | {{plan.operations.fee}} | One shop running three or more templates together, a shop with branches, or one that's usually above {{plan.business.allowance}} messages | {{plan.operations.allowance}} |

A message is one customer message the agent handles. Bookings with deposits, Fees and Orders are Business. A shop with no money moving is Basic. Each branch is its own shop. The Operator sets the price they charge the shop.

A shop counts for a month when it was live on 15 or more days of it.

## extra | Extra messages, WhatsApp and the balance

- **Extra messages:** {{overage.extra}} for each 1,000 customer messages above the shop's included number. They're paid from the Operator's recharge balance, {{overage.block}} at a time. Nothing is charged without the balance. If the balance is empty, the shop's agent switches to button menus, never to silence, and every limit still holds.
- **WhatsApp:** passed on at cost, with GST, never inside a plan price. The balance pays what Meta charges, and the WhatsApp provider's per-message fee while the pilot uses one. We suggest it goes on the shop's bill as its own line.
- **The recharge's payment fee:** passed on at cost: Razorpay's fee plus GST, at the rate on the pricing page, comes off the recharge before it reaches the balance. You see both numbers before you pay.
- **The AI limit:** each shop can use up to {{ai.cap}} of AI for each 1,000 messages it has that month. An ordinary shop uses far less. If a shop reaches it, its agent keeps answering with its rules and menus until the month ends, and you're told once.
- **Razorpay for the shop's own payments:** the shop pays Razorpay's fee to Razorpay. Geometer doesn't charge it.

## builders | Builders: one licence for each client business

For builders who run agents on their own server, with their own AI key and their own WhatsApp account.

Table: Price to the builder for each live client business a month, before GST
| Licence | Price | What it covers |
| --- | --- | --- |
| Builder licence | {{licence.builder.fee}}, flat | All of that client business's agents, Geometer's templates or your own: Guard, the signed licence, alerts from outside your server, the monthly report under your name, crash tests and updates |

- **What counts:** one client business at one location that was live on 15 or more days of the month. Its agents share one licence.
- **Fair use:** up to {{licence.builder.fair-use.agents}} agents and {{licence.builder.fair-use.actions}} guarded actions a month for one client business. A small company running its own agents takes the same licence within the same limits. Above them, or for enterprise needs, write to hello@geometer.dev about a Guard contract.
- **Not included:** no message allowance and no balance. Your server, AI key and WhatsApp are your own, and so are their bills. There's no volume discount.

## example | Two examples

An Operator has two Business shops and one Basic shop, all live all month, none over its messages.

```text
2 x {{plan.business.fee}} + 1 x {{plan.basic.fee}} a month, before GST, plus WhatsApp at cost
```

A builder looks after three client businesses. One of them, a salon, runs two agents: bookings and orders.

```text
3 client businesses x {{licence.builder.fee}} a month, before GST
```

## notes | Good to know

- The prices are Geometer's price to the Operator or builder, before GST.
- There's no discount on either list. The first {{innovator.places}} builders and Operators with a shop live get the Innovator badge and a vote on the next template.
- Any change to these prices is shown on the pricing page before it applies to anyone.
- Every price, allowance and limit on this page is filled in from Geometer's dated price list in force ({{date}}), the same list the pricing page reads.
