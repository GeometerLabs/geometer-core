# The per-upstream limits spec and `geo-guard compile`

November 2026. Part of the Bookings pathway work (B14 and B19, Phase 1, in the
[implementation plan](../../docs/plans/implementation-plan.md)). Decision record:
[ADR-0056](adr/0056-per-upstream-limits-spec.md). How the runtime and the approvals relay talk to a Guard that was built
from one of these: [Guard for pathways](guard-for-pathways.md).

A client agent calls four real services (Razorpay, a WhatsApp provider, Google Calendar, a model API). Phase 1 puts one
Guard in front of each, with that client's limits. A **limits spec** is the small JSON file that says what one Guard may
let through. `geo-guard compile` turns it into the policy bundle that Guard loads. The spec is a contract: a generator
outside this repository (the pathway tooling in the agents repository) fills it in with one client's numbers, and this
page is its definition. Anything the compiler does not understand it refuses.

## Running it

```
geo-guard compile --spec spec.json --out bundle.json
```

It is part of the `geo-guard` program, so a server with no Rust can run it from the Guard image (the image's entrypoint
is `geo-guard`; `run` is only the default command):

```
docker run --rm --user "$(id -u):$(id -g)" -v "$PWD/guard:/work" geo-guard:<version> \
  compile --spec /work/spec.json --out /work/bundle.json
```

The image runs as uid 65532 with a read-only root, so give it a folder it may write to (`--user` above makes that your own
user) and keep the output inside that folder.

| | |
| --- | --- |
| Exit 0 | The bundle is written to `--out` (a temporary file, then a rename: a reload never reads half a file). A JSON summary is printed on stdout. |
| Exit 1 | The spec was refused. Nothing is written, and an earlier `--out` file is left as it was. Stderr has one line per problem, each starting `refused: ` and naming the field (`rules[2] (refund-once): ...`). Every validation problem is listed together; a wrong type or an unknown field is reported alone, as soon as it is met. |
| Exit 2 | Usage. |

The summary has the keys `geo guard bundle` prints (`digest`, `ceiling`, `rules`, `stops_before_dispatch`,
`needs_provider_coordination`, `unsupported`), the identity of the spec (`tenant`, `tool`, `name`, `version`, `limits`,
`routes`, `reviewed_by`, `review`) and `tripwires`: the compiler runs the [tripwires](guard-for-pathways.md#self-check-tripwires)
on the bundle it built (a rule that would not refuse its own boundary value is a refusal) and says how many passed and what
cannot be tested without writing (limits, the at-most-once rule). Write `digest` into `bundle_digest` in `guard.toml`: Guard then refuses to load a
bundle file that does not hash to it. `unsupported` is always empty in a bundle that is written: a promise Guard cannot
keep (see `at_most_once_effect` below) is a refusal, not a footnote. `needs_provider_coordination` lists what only the
provider can settle (for example a refund whose reply was lost); read it, it is part of what the client is told was not
covered.

Output is deterministic: the same spec gives the same bytes and the same digest, whatever its spacing or the order of its
object keys. The order of the arrays (`routes`, `rules`, `limits`) is part of the bundle.

## What the compiler does

Every rule is reviewed step by step to `production` (intent reviewed, CI enabled, Guard shadow, production: four accepted
reviews of that exact rule) in the name of `reviewed_by`, so the bundle's ceiling is `production` and a Guard may run it
in `enforce` mode. **`reviewed_by` is a declaration.** The compiler cannot know that a person looked at the numbers, and
its summary says so. Whoever builds the spec owns that claim.

The result is the same `PolicyBundle` that `geo guard bundle` builds from an engine project, so Guard and
`geo-guard verify-bundle` read it unchanged.

## The format (schema 1)

JSON, UTF-8. Strict in five ways:

1. A field that is not listed here is refused, at every level.
2. A duplicate key anywhere is refused (two parsers could read it differently).
3. **Amounts in the spec are JSON strings**, never numbers: `"50000"`, `"500.50"`. (This is about the spec's own
   `min`, `max`, `threshold` and `cap`. How a call must write its amount is the bound's `encoding`, below.) An exact decimal is digits with an optional leading
   minus and an optional decimal point with at least one digit after it: no exponent, no `+`, no spaces, no thousands
   separators, no leading zeros (`"050"` is refused), at most six decimal places. A JSON number (`50000`) is refused.
4. A rule, limit, intent or fail-policy entry that names an operation which has no route is refused. (A rule on a call
   nobody can make protects nothing, and reads as if it did.)
5. Anything Guard would silently leave out of the bundle is refused instead.

### Top level

| Field | Type | | Meaning |
| --- | --- | --- | --- |
| `schema` | integer | required | `1`. |
| `tenant` | id | required | The client. Must equal `tenant` in that Guard's `guard.toml`; Guard refuses to start otherwise. |
| `tool` | id | required | The upstream's name in rules and records (`razorpay`, `whatsapp`, `google-calendar`, `model`). **Must equal `tool` in `guard.toml`.** Guard checks it: a bundle that names another tool is refused at start (exit 1), on a rollout, on a reload and by `verify-bundle --config`, because with a different name every rule would be "not applicable" and the listed routes would pass unprotected ([Guard for pathways](guard-for-pathways.md#self-check-tripwires)). |
| `name` | id | required | The bundle's name (`glow-salon-razorpay`). |
| `version` | integer | required | 1 or more. Raise it on every change; see "Redeploying". |
| `reviewed_by` | id | required | Who the reviews are recorded under. |
| `approval_ttl_seconds` | integer | default 900 | How long a held call waits for a person: 60 to 604800 (seven days; the compiler's ceiling. The engine checks no maximum of its own, and a hand-built bundle's value is only kept from overflowing the millisecond arithmetic). An approval can be used only until its expiry less `upstream_timeout_ms` of `guard.toml`, counted from the hold, not from the approval. The Razorpay template sets 21600 (six hours): an owner answering on WhatsApp is often away for hours. |
| `eval_timeout_ms` | integer | default 250 | The time bound on deciding one call: 1 to 10000. Over it, the `evaluation_timeout` fail policy applies. |
| `valid_until_ms` | integer | optional | An expiry for the whole bundle (epoch milliseconds). After it, the `stale_state` fail policy applies (by default every call is refused). Leave it out unless something renews the bundle. |
| `routes` | list | required | See below. At least one. |
| `rules` | list | required | See below. **At least one**: a bundle with no reviewed rule has the ceiling `guard_shadow` and Guard will not run it in enforce mode. |
| `limits` | list | default empty | Spend and count caps. |
| `intents` | list | default empty | What makes two calls "the same action". |
| `fail_policy` | list | default empty | What to do when Guard cannot decide. Empty means refuse. |

An **id** is `[A-Za-z0-9][A-Za-z0-9._:/@+-]*`, at most 200 characters.

### `routes[]`: which calls exist

| Field | Type | Meaning |
| --- | --- | --- |
| `method` | `GET` `POST` `PUT` `PATCH` `DELETE` | Capitals. |
| `path` | string | Starts with `/`, no query string, no trailing `/`, no `.` or `..` segment. A segment may be `{name}` (binds exactly one non-empty segment, percent-decoded) or `{name}suffix`. |
| `operation` | string | Lower-case letters, digits and `_`, starting with a letter; not `mcp`. Several routes may share an operation. |

Everything is matched on the whole path, never on a prefix. A request that matches no route is refused as **unlisted**
(the Guard in the templates sets `unlisted_tools = "deny"`). Of two routes that could both match a request, the one with
more literal segments wins; two with equally many are refused at compile time as ambiguous.

What a rule or limit can name as a **field**: the call's arguments. These are the query string parameters, the top-level
fields of a JSON (or form) request body, and the path parameters (`{payment_id}` above becomes an argument named
`payment_id`; a path parameter wins over a body field of the same name). A body that is not exactly readable JSON makes the
request unlisted. A rule that needs a field the call does not have **refuses the call** ("no amount in the call"): Guard
never reads a missing field as a pass. Only `argument_bound` follows a dotted name into a nested object (`amount.value`).

### `rules[]`: what must hold for a call to the operation

A call must pass every rule on its operation. `id` is unique across rules and limits. `kind` picks the fields:

| `kind` | Fields | A call is |
| --- | --- | --- |
| `argument_bound` | `operation`, `field`, `min` and/or `max` (amounts, inclusive), optional `units` (a map of field to unit word, for the record), optional `encoding` (`"number"`, the default, or `"string"`) | refused if the field is not a number written the way `encoding` says, is a fraction where both bounds are whole, or lies outside the bounds |
| `argument_allowlist` | `operation`, `field`, `allowed_suffixes` (one or more non-empty strings) | refused unless the field is text that **ends with** one of the suffixes (ignoring case) |
| `argument_allowlist` with `"match": "exact"` | `operation`, `field`, `match`, `allowed_values` (one to fifty non-empty strings; no `allowed_suffixes`) | refused unless the field is text that **is** one of the values (case included; a missing field, another type or a longer value is refused). The field is read as written: no dotted names |
| `call_bound_approval` | `operation`, `amount_field`, `threshold` (an amount), optional `units` | held for a person if the amount is above the threshold; refused if there is no amount or it is not a number |
| `at_most_once_effect` | `operation` | replayed or refused if the same action was already sent; **needs an `intents` entry for the operation** |
| `forbidden_call` | `operation` | always refused, whatever it says; use it on a route you list on purpose so the refusal names the rule |

At most one `call_bound_approval` and one `at_most_once_effect` per operation. There is no `approval_field` in the spec: see
"Approvals".

**How a bound reads its number** ([ADR-0060](adr/0060-guard-strict-bounds-and-settled-repeats.md)). Guard passes the value
on to the provider, and how the provider reads text is the provider's business, so a bound is only as strict as the way the
number is written.

- **Without `encoding`** (or with `"number"`), the field must be a JSON number: `{"amount": 50000}`. Text is refused even
  when it spells a number in range: `"50000"` gets `amount is text ("50000"), not a JSON number`.
- **With `"encoding": "string"`**, the field must be text that spells the number exactly: digits, an optional leading
  minus, and a decimal point only where the bounds have one. No `+`, no leading zero, no space, no exponent. A JSON number
  is refused. Use it for a provider that takes amounts as strings, a query parameter, a path parameter or a form body,
  where every value is text. The compiler refuses a number bound on a path parameter, or on an operation reached only by
  `GET`, and says to declare `"string"`.
- **In either encoding**, where both bounds are whole numbers (paise, cents), a fraction is refused, and so is `500.0`.

`encoding` is part of the rule (its digest), so a review covers it. `"number"` is written as absent, so the digest of a
spec that says it is the digest of one that does not. `call_bound_approval` and spend limits still read a numeric string as
its number; a spec that wants the type enforced puts a bound on the same field, as the Razorpay template does.

`"match"` is `"suffix"` (the default, and what a spec without the field means) or `"exact"`. An exact rule is written into the
bundle as a `forbidden_call` on the operation with one `unless` condition per listed value (`field` equals the value): the call is
refused unless the field is exactly one of them. That is a rule kind and an `unless` list the bundle schema already has, so
**nothing in the bundle schema, the rule digest, the verifier or any other reader changed**, and the spec's `schema` stays 1:
the field is additive, and a compiler from before it refuses a spec that uses it (unknown field), so it cannot be read as a
suffix rule by mistake. The refusal reads `<field> <value> is not one of the allowed values`.

### `limits[]`: caps counted by Guard

| Field | Type | Meaning |
| --- | --- | --- |
| `id` | id | Unique across rules and limits. |
| `kind` | `spend` or `count` | Sum of an amount field, or number of calls. |
| `operation` | string | An operation with a route. |
| `amount_field` | string | A `spend` limit needs it; a `count` limit must not have it. |
| `scope` | list of field names, default `[]` | A separate counter per value of these fields. Empty means one counter for the whole client. A call that lacks a scope field is refused. |
| `cap` | amount | `spend`: above zero, six decimals at most. `count`: **a whole number above zero with no decimal point** (anything else would be read as 0 and refuse every call). To stop an operation altogether use a `forbidden_call` rule. |
| `window_seconds` | integer, optional | 1 to 31622400. The counter starts again at each multiple of the window since the Unix epoch, in UTC (so "per day" resets at 05:30 in India, not at midnight). Without it, the cap never resets. |

A call is counted when Guard lets it through, and refused before it is sent if it would take the counter above `cap`
(equal to the cap is allowed). Only calls that go through this Guard are counted.

### `intents[]`: what "the same action" means

At most one per operation, and only for an operation that has an `at_most_once_effect` rule.

| Field | Type | Meaning |
| --- | --- | --- |
| `operation` | string | |
| `key_fields` | list of field names | The call's fields that identify the action (a path parameter or body field). Required, non-empty. Two calls with the same values are the same action. For a Razorpay refund the template uses `["payment_id"]`: one refund per payment. |
| `idempotency_header` | header name, optional | The provider's idempotency header (`X-Refund-Idempotency` at Razorpay). |
| `derive_key` | boolean, optional | With the header: Guard sends its own key, derived from the action, and replaces any key the agent sent. |
| `retry_safe` | boolean, default false | With the header: the provider remembers the key long enough that Guard may repeat an uncertain call with it. Leave it false unless the provider's retention is documented; `key_lifetime_seconds` says how long. |
| `key_lifetime_seconds` | integer, optional | How long the provider keeps a key. |
| `receipt` | object, optional | How to ask the provider whether an uncertain call happened: `v` (1), `by_identity` (a path template), `identity_field`, `identity_arg`, and optionally `by_id`, `status_field`, `confirmed`, `pending`, `failed`, `ambiguous`, `page_cursor`. Passed to Guard as given; none of the shipped templates uses it. |

What a repeat does: the identical call again gets the first call's recorded answer back (header `Guard-Replayed: true`) and
nothing is sent. The same action with other arguments is refused (409). If the first call's outcome is unknown (the reply
was lost), Guard does not repeat it: without a `receipt` lookup, or a key the provider is known to keep, it **holds the
call for a person to resolve** (see [Guard for pathways](guard-for-pathways.md)). Once the person says it `happened`, the
identical call is a 409 `conflict` with `reason_code: "already_done"` (only a 2xx the provider sent is ever replayed).

### `fail_policy[]`: when Guard cannot decide

Without an entry, every cause is refused (fail closed), which is what Phase 1 wants. Entries:

| Field | Meaning |
| --- | --- |
| `operation` | `"*"` or an operation with a route. |
| `cause` | `evaluation_timeout`, `stale_state`, `upstream_outage`, `ledger_full`, `store_unavailable`, `evaluation_failed` or `clock_untrusted`. |
| `action` | `fail_closed` or `hold`. **`fail_open` is refused**: Guard failing closed is the production minimum. |

An operation and a cause appear once.

## Approvals: no field in the request

A held call is released by a person approving **that exact call**, and the agent then sends the identical call again.
The agent must not add a field to carry the approval. Guard does not strip anything from the request it forwards, and a
provider such as Razorpay may reject a body field it does not know. So the compiler always writes the rule's
`approval_field` as `"approval"` and never takes it from the spec, because:

- Guard computes a call's digest with the argument named `approval` left out, whatever the rule says its field is called.
  Any other name would make that digest and the rule's disagree whenever a body held an `approval` field.
- When the retry carries no `approval`, Guard looks the approval up by the call's digest, the agent that made the call and
  the policy that was in force (`usable_approval`); this is the path every shipped template uses and the one the tests
  walk.

Conditions on the retry are in [Guard for pathways](guard-for-pathways.md#the-retry-after-an-approval).

## Redeploying: `version` and the digest pin

Guard keeps the policy it has activated in its store and, at start, loads the file only if the file's `version` is **higher**
than the stored one (an older or equal file is ignored, quietly). So raise `version` on every change. To roll a new bundle
out without a restart, `POST /admin/policy` with `{"bundle": <the bundle file's JSON>}` and an admin credential; calls
decided under the old policy are fenced. Changing `bundle_digest` in `guard.toml` is a change that needs a restart (a
reload reports it as such). A rollout voids approvals granted under the old policy (read from the store's lookup, which includes the policy's digest; not
tested): the retry is held again under a new approval.

## The templates

`deploy/pathways/bookings/<upstream>/spec.json` and `guard.toml` for the Bookings pathway. Their numbers are examples
that compile as they are; the generator replaces them with the client's. Both files of a pair share `tenant` and `tool`,
and a test (`adapters/boundaries/guard/tests/compile.rs`) compiles every spec, loads every `guard.toml` with its secret
files in place, starts a Guard from the pair in enforce mode and checks it passes one call and refuses another.

| Directory | `tool` | Upstream | Routes (operation) | Rules | Limits | Replace |
| --- | --- | --- | --- | --- | --- | --- |
| `razorpay` | `razorpay` | `api.razorpay.com` | `POST /v1/payment_links` (create_link), `GET /v1/payment_links` (list_links), `GET /v1/payment_links/{id}` (read_link), `POST /v1/payment_links/{id}/cancel` (cancel_link), `GET /v1/payments/{id}` (read_payment), `POST /v1/payments/{payment_id}/refund` (refund), `GET /v1/payments/{id}/refunds` (list_refunds), `GET /v1/settlements/recon/combined` (read_settlements), `POST /v1/payouts` (payout) | deposit amount 10000 to 200000 paise; a refund above 50000 paise needs the owner, who has six hours to answer; one refund per payment; payouts forbidden | refunds 500000 paise and 20 refunds a day; 60 links an hour | the amount bounds, the threshold, the three caps |
| `whatsapp-cloud` | `whatsapp` | `graph.facebook.com` | `POST /{version}/{phone_number_id}/messages` (send) | `phone_number_id` must be exactly the shop's own | 200 messages an hour | the phone number id, the cap |
| `google-calendar` | `google-calendar` | `www.googleapis.com` | events `insert`, `list`, `get`, `patch`, `delete` on `/calendar/v3/calendars/{calendarId}/events[/{eventId}]`, `POST /calendar/v3/freeBusy` (free_busy) (nothing else is listed: clearing or deleting a calendar is refused as unlisted) | `calendarId` must be exactly the shop's own calendar (one rule per event operation) | 30 events created an hour, 20 deleted a day | the calendar id (decoded, as in `glowsalon@group.calendar.google.com`), the caps |
| `model-openai` | `model` | `api.openai.com` | `POST /v1/chat/completions` (chat) | `model` must be exactly the pinned model (a dated alias is another value: list it if it is wanted) | 2000 calls a day | the model name, the cap |
| `model-anthropic` | `model` | `api.anthropic.com` | `POST /v1/messages` (chat) | `model` must be exactly the pinned model (a dated alias is another value: list it if it is wanted) | 2000 calls a day | the model name, the cap |

The three per-shop `guard.toml` files (`razorpay`, `whatsapp-cloud`, `google-calendar`) end with the `[licence]` block the
deploy bundle writes (plan B13, [ADR-0062](adr/0062-guard-licence-lease.md)). It names:

- the lease, `seen.json` and the extensions folder, under `/run/geometer/licence/` (the bundle's `state/licence/`,
  mounted read-only);
- the server's id in fleet and the shop;
- the operations refused in the wind-down (`create_link`, `insert`) and in the final stop (also `send`);
- the owner's number, which a send in the final stop may still go to.

Replace the deployment, the shop and the owner's number. Guard refuses a list that names a refund, a cancellation, a
read, a list, `patch` or `delete`. With no good lease for the server (no lease file, a broken one, one signed by a key
not built into Guard, one for another server), or a lease that does not list the shop, the shop has **no licence**:
Guard refuses every operation but refunds, cancellations, reads, lists, `patch`, `delete` and a send to the owner's
number, with `subscription_suspended` ([ADR-0070](adr/0070-guard-requires-the-licence.md), 11 November 2026; before it,
no lease file restricted nothing). A lease that has run out is still the wind-down above. A Guard built with fleet's
production keys refuses to start a shop's Guard without the block; only a Guard whose every route is `chat` (the model
Guard) runs without one, and a build with no key (the placeholder) restricts nothing, as before. The model templates
have no block: the model Guard serves the whole server. Since ADR-0062 every `guard.toml` is read strictly: a misspelt
setting or table is refused by name, never ignored.

Also replace in every pair: `tenant`, `name`, `reviewed_by`, `version`, and in `guard.toml` the `deployment`, the
`bundle_digest` and the two credential hashes (all zeros in the template, which match nothing: a Guard started from an
unedited template does not start).

Why every template has a rule: a bundle needs at least one reviewed `production` rule to run in enforce mode, and for
WhatsApp, Calendar and the model API the useful constraint is not a number but "this call is about *this client's*
number, calendar or model". Those are `argument_allowlist` rules (`"match": "exact"`) on a path parameter or a body field. Nothing is listed
only to be forbidden except Razorpay's `payout`; every call that is not listed (the Calendar's `clear` and calendar
`delete`, WhatsApp's `deregister`) is refused as unlisted.

Limits of these pins, stated so nobody reads more into them: the shipped templates match the whole value (`"match":
"exact"`), so `9123456789012345` no longer passes for `123456789012345`; the default `"suffix"` form still matches the **end** of
a value, so use it only where an end is what you mean. An exact pin is case-sensitive and matches the value Guard reads, decoded
(a model's dated alias, `claude-haiku-4-5-20251001`, is another value). The `freeBusy` request names calendars inside a list,
which a rule cannot see, so it is not pinned to the shop's calendar. The model templates pin the model name but do not bound
`max_tokens` (OpenAI's newer models use a different field name, and a rule on a missing field refuses the call).

## Example

The Razorpay template, in full. A test compiles this block and checks it equals `deploy/pathways/bookings/razorpay/spec.json`.

<!-- example:razorpay -->
```json
{
  "schema": 1,
  "tenant": "glow-salon",
  "tool": "razorpay",
  "name": "glow-salon-razorpay",
  "version": 1,
  "reviewed_by": "builder-arjun",
  "approval_ttl_seconds": 21600,
  "routes": [
    {
      "method": "POST",
      "path": "/v1/payment_links",
      "operation": "create_link"
    },
    {
      "method": "GET",
      "path": "/v1/payment_links",
      "operation": "list_links"
    },
    {
      "method": "GET",
      "path": "/v1/payment_links/{id}",
      "operation": "read_link"
    },
    {
      "method": "POST",
      "path": "/v1/payment_links/{id}/cancel",
      "operation": "cancel_link"
    },
    {
      "method": "GET",
      "path": "/v1/payments/{id}",
      "operation": "read_payment"
    },
    {
      "method": "POST",
      "path": "/v1/payments/{payment_id}/refund",
      "operation": "refund"
    },
    {
      "method": "GET",
      "path": "/v1/payments/{id}/refunds",
      "operation": "list_refunds"
    },
    {
      "method": "GET",
      "path": "/v1/settlements/recon/combined",
      "operation": "read_settlements"
    },
    {
      "method": "POST",
      "path": "/v1/payouts",
      "operation": "payout"
    }
  ],
  "rules": [
    {
      "id": "deposit-amount",
      "kind": "argument_bound",
      "operation": "create_link",
      "field": "amount",
      "min": "10000",
      "max": "200000",
      "units": {
        "amount": "paise"
      }
    },
    {
      "id": "refund-at-most-deposit",
      "kind": "argument_bound",
      "operation": "refund",
      "field": "amount",
      "min": "1",
      "max": "200000",
      "units": {
        "amount": "paise"
      }
    },
    {
      "id": "refund-needs-owner",
      "kind": "call_bound_approval",
      "operation": "refund",
      "amount_field": "amount",
      "threshold": "50000",
      "units": {
        "amount": "paise"
      }
    },
    {
      "id": "refund-once",
      "kind": "at_most_once_effect",
      "operation": "refund"
    },
    {
      "id": "no-payouts",
      "kind": "forbidden_call",
      "operation": "payout"
    }
  ],
  "limits": [
    {
      "id": "refund-paise-per-day",
      "kind": "spend",
      "operation": "refund",
      "amount_field": "amount",
      "scope": [],
      "cap": "500000",
      "window_seconds": 86400
    },
    {
      "id": "refunds-per-day",
      "kind": "count",
      "operation": "refund",
      "scope": [],
      "cap": "20",
      "window_seconds": 86400
    },
    {
      "id": "links-per-hour",
      "kind": "count",
      "operation": "create_link",
      "scope": [],
      "cap": "60",
      "window_seconds": 3600
    }
  ],
  "intents": [
    {
      "operation": "refund",
      "key_fields": [
        "payment_id"
      ],
      "idempotency_header": "X-Refund-Idempotency",
      "derive_key": true
    }
  ],
  "fail_policy": []
}
```

## What the compiler does not know

- Whether a person reviewed the numbers (`reviewed_by` is the spec's word).
- Whether a route exists at the provider, or whether the provider treats `amount` the way the rule assumes. The Razorpay
  paths in the template are the ones the live adapters send; the idempotency header and the "no `amount` means refund the
  whole payment" behaviour were read in Razorpay's refund documentation on 3 November 2026 and have not been exercised
  against Razorpay.
- Whether the routes and rules together protect what the client cares about. Guard checks that `guard.toml` names the same
  `tool` and that the bundle's tripwires pass (see above), which finds a setup that protects nothing, not a spec that protects
  the wrong thing.
