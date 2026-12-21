# ADR-0060: Guard reads a bounded number only as the provider would, and a settled repeat says it is done

Status: **accepted (8 November 2026).** Fixes the two places where Guard differed from its own docs, found while building
the companies kit (B58, workspace [implementation plan](../../../docs/plans/implementation-plan.md), build log of 5
November). Built and tested locally; no qualification case was run for it and `qualification/status.toml` is unchanged.
Paths are from the monorepo root.

## Context

1. **A numeric string passed an `argument_bound`.** `geo_rules::calls::decide_call` reads an argument as an exact number,
   and it reads text that spells one (`"500"`, `"80.00"`) the same way. That is deliberate for Explore: a recorded call is
   judged by the number it means, and the user docs say the agent may send it either way. Guard is different. It sits in
   front of a provider, and how the provider reads `"500"` is the provider's business: it may take it as 500, refuse it,
   or read it some other way. Guard had checked a number it read for itself and passed the text on, so a bound was only as
   strict as the provider's parser. `i128::parse` also took `"+500"`. The limits spec said a call "is refused if the field
   is not a number", which the engine did not do. Form bodies, query strings and path parameters are always text, so a bound
   on one of them can only work if text is read on purpose.
2. **After `POST /admin/intents/resolve` with `happened`, the identical call got a 409 `conflict`.** The pathways doc said
   it "is answered with the recorded outcome". There is no recorded outcome to answer with: the reply was lost, or it was
   the provider's 5xx. When it was a 5xx, the store kept that reply (`response = COALESCE(new, old)`), so Guard
   *replayed the 500* with `Guard-Replayed: true` after the operator had settled the intent. A runtime then read the
   refund as "may have happened" again. When the reply was lost, the 409 carried the same code as "the same action with
   other arguments". The operator's name was recorded nowhere: not on the intent, and not in the evidence ledger.

## Decision

1. **Guard reads a bounded argument only in the encoding the rule declares** (`geo_rules::calls::wire_number_problem`,
   applied by Guard's rule evaluator before `decide_call`, so the tripwires use it too). `RuleBody::ArgumentBound` gains
   an optional `encoding`. When it is absent, the argument must be a JSON number. When it is `"string"`, it must be a JSON
   string (or a query, path or form value) that spells the number exactly: canonical digits, an optional leading minus, no
   `+`, no leading zero, no spaces, no exponent. Where both bounds are whole numbers, a fraction is refused in either
   encoding (`500.5`, and also `500.0`). Anything else is refused by name, with the rule's id. A missing or null argument
   is refused as before ("no amount in the call"). An unknown encoding value is refused.
2. **The declaration is in the rule's meaning, so the reviewed digest covers it.** It is written only when set, so the
   digest of every existing rule and bundle (the Razorpay template's included) is unchanged. A binding-only field would
   have let a reviewed rule change what it admits without changing its digest.
3. **Explore keeps reading text and numbers alike.** `decide_call` is unchanged and remains the single implementation of
   what a bound *means*. What Guard adds is a check of how the value is *written*, because only Guard hands the value to
   a provider. This is the one place where Guard refuses a call that Explore would judge within the bound. The calls.rs
   module doc says so.
4. **The limits spec takes `"encoding": "number" | "string"`** on `argument_bound` (default `number`, which is written as
   absent). The compiler refuses a number-encoded bound on a path parameter, and on an operation whose only routes are
   `GET` (there, the field can only come from the query string), saying to declare `"string"`. Every value Guard can see
   there is text, so such a bound would refuse every call.
5. **A new tripwire per bound:** the bound's own edge value (allowed by the range) written the other way: as text for a
   number-encoded bound (`"200000"`), or with a `+` for a string-encoded one (`"+50"`). It must be refused. A Guard that
   went back to reading text as a number fails it. Tripwire counts grow by one per `argument_bound` (the Razorpay template:
   6 becomes 8).
6. **`call_bound_approval` and spend limits still read a numeric string as its number.** Many deployments hold text
   amounts for approval today (the test world's money is text), and a hold is never a pass. A spec that wants the type
   enforced puts an `argument_bound` on the same field, as the Razorpay template does.
7. **A settled repeat is a 409 `conflict` with `reason_code: "already_done"`, not a replay** (`IntentPlan::AlreadyDone`).
   Its `detail` holds the intent, its state, `confirmed_by` and the provider status that was recorded. Only a 2xx reply
   the provider sent is ever replayed. The docs are corrected, not the engine's code. Callers do not rely on getting a
   replay back: the companies kit asserts "not a 201, nothing sent", and the agents runtime looks at the provider's own
   list before it sends. `reason_code` follows the additive pattern of `limit_exceeded`: `code` stays `conflict`, so no
   existing client changes behaviour, and a client that reads `reason_code` can tell "done" from "the same action with
   other arguments".
8. **Who settled an intent is recorded.** `happened` sets `confirmed_by = "operator:<admin id>"` and
   `effect = committed` on the intent (a reconciled intent never moves again). Both resolutions write a
   `control:intent_resolved` evidence entry naming the admin. `did_not_happen` sets no facts on the intent, because the
   next attempt's own facts must not be mixed with it.

## Consequences

- A spec whose provider takes a number as text must say `"encoding": "string"`; without it every such call is refused
  with a reason that says so. None of the shipped templates or the agents repository's generated specs bound a text
  field: their bounds are on JSON-number amounts in a JSON body (`deploy/pathways/bookings/razorpay/spec.json`,
  `agents/modules/payments/guard-limits.ts`, `agents/companies/examples/refunds-api/spec.json`).
- A client that sends a float where the bounds are whole numbers (Python's `json.dumps(500.0)` gives `500.0`) is now
  refused.
- The agents repository's companies kit asserted the old behaviour in words. Its end-to-end test expects `"60000"`
  written as a string to be refused "above the highest allowed value"; it is still a 403, now with "is text ... not a
  JSON number". The kit's `openapi-to-spec` suggests bounds on numeric *query* parameters, which must now carry
  `"encoding": "string"`.
- `already_done` is new: a runtime that wants to tell the customer "done" reads it. Without that, it treats the 409 as
  before.
- Contracts: one optional field on `argument_bound` (Rust, TypeScript and Python bindings regenerated).

## Reconsider when

- A provider takes a number as a decimal string with a fixed scale (`"10.00"`, never `"10"`): `encoding` would need a
  scale, or a third value.
- Explore should predict Guard's refusals of text (for example a check that reports "Guard would refuse this call's
  encoding"): the same function would then be applied to recorded calls, as a separate finding.
- A provider documents that its idempotency key keeps the reply: a settled repeat could then be asked of the provider
  instead of answered from Guard's record.
