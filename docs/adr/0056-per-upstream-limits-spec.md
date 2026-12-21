# ADR-0056: A per-upstream limits spec and `geo-guard compile`

Status: **accepted (3 November 2026).** Implements the Phase 1 half of B14 (Guard production minimum) and B19 (Guard with
several upstreams) in the workspace [implementation plan](../../../docs/plans/implementation-plan.md). Built and tested
locally; no qualification case was run for it and `qualification/status.toml` is unchanged. Paths are from the monorepo
root.

## Context

A Bookings client agent calls Razorpay, a WhatsApp provider, Google Calendar and a model API. The plan puts one Guard in
front of each (B19 Phase 1: one instance per upstream, no engine change), each with that client's limits, and the builder
self-hosts the deploy bundle on a server with no Rust (plan section 6). Guard already does the work: templated REST routes,
`unlisted_tools = "deny"`, argument bounds, exact-call approvals, at-most-once intents, spend and count limits with
windows, a fail policy, `POST /admin/reload`, `${file:...}` secrets. What it lacked was a way to build the policy bundle for
a client from numbers, in the Guard image: a bundle came only from an engine project's reviewed rules
(`crates/geo-host/src/guard.rs`, `bundle`). The numbers come from a generator in the agents repository (Node), so the input
is a contract between repositories.

## Decision

1. **A JSON spec (schema 1) and `geo-guard compile --spec --out`**, in the `geo-guard` binary
   (`adapters/boundaries/guard/src/compile.rs`), documented in [guard-limits-spec.md](../guard-limits-spec.md). The compiler
   is strict: unknown fields, duplicate keys, amounts that are not exact decimal strings, any rule, limit, intent or fail
   entry that names an operation with no route, and everything Guard would silently leave out of a bundle are refused, all
   problems together, and nothing is written. Output is deterministic and carries no hash of the spec.
2. **Every rule is reviewed to `production` by `reviewed_by`**, through the four steps `geo_rules` requires, so the same
   bundle type and the same `geo_rules::guard::build` are used as for engine projects. `reviewed_by` is the spec's
   declaration; the output says the compiler did not check a person looked.
3. **The approval field is fixed to `approval` and absent from the spec.** The agent retries the identical call with no
   added field; Guard finds the approval by the call's digest, the agent and the policy. Reason: the engine excludes the
   literal `approval` from the digest whatever the rule's field is called, forwards the body unchanged, and Razorpay may
   reject a field it does not know.
4. **`fail_open` is refused.** Fail closed is the production minimum. `hold` and `fail_closed` are accepted.
5. **A promise Guard cannot keep is a refusal, not a footnote**: an `at_most_once_effect` rule without an `intents` entry
   (Guard would drop it into `unsupported`), an intent without its rule, a count cap that is not a whole number (the engine
   reads it as 0), a bundle with no rule (its ceiling would be `guard_shadow`, which cannot enforce).
6. **A fifth rule kind, `argument_allowlist`**, is in the spec beside the four the plan named (`argument_bound`,
   `call_bound_approval`, `at_most_once_effect`, `forbidden_call`). The WhatsApp, Calendar and model templates need one
   production rule to run in enforce mode, and the constraint worth stating there is "this call is about this client's
   number, calendar or model", which is an allowlist on a path parameter or a body field.
7. **Templates under `deploy/pathways/bookings/`** (a `spec.json` and a production-profile `guard.toml` per upstream; two
   model APIs because they are two hosts with two auth headers), tested by compiling each and starting a Guard from each
   pair. They sit with the other deploy inputs, not in `examples/`, which Cargo scans.
8. **The Guard image's entrypoint is `geo-guard` and `run` is the default command**, so the image also runs `compile`
   on a server with no Rust.

## Alternatives considered

- **Let a limits-only bundle run in enforce mode** (a change in `geo-rules`/Guard so that an empty rule set is "production").
  Rejected here: it changes what the engine means by a production bundle and is the owner's decision, not a by-product of a
  deploy tool.
- **A configurable `approval_field`**, or telling the agent to put the approval id in the body. Rejected: it breaks
  providers that refuse unknown fields and has no benefit over the digest lookup.
- **Compile in Node.** Rejected: two implementations of the bundle's canonical bytes and digest, in a trust path.

## Consequences

- A builder's server compiles a client's bundle from the image, and a Guard started from the output with the template
  `guard.toml` enforces. The runtime and the approvals relay have a written wire contract
  ([guard-for-pathways.md](../guard-for-pathways.md)) that tests assert.
- Findings that are not fixed here are in Deferred D75, the main one being that Guard does not check the bundle's tool
  against `tool` in `guard.toml`.
- `docker run IMAGE --config x` no longer runs Guard; `run` must be written. The Kubernetes manifests already do.
- The spec is a cross-repository contract: a change to it is a new `schema` number, and the compiler refuses a schema it
  does not know.

## Reconsider when

The first live client's Guards are set up; a pathway needs `fail_open`, a whole-value allowlist or a `receipt` lookup; Phase 2
(one Guard per client with routing, B19) replaces one Guard per upstream; the engine-run crash test needs these Guards as
actors.

## Addendum (3 November 2026, later): Guard checks its own protection; exact allowlists; limit reasons; approval lifetime

Status: **accepted**, built and tested locally; no qualification case was run. The bundle schema (`contracts/schemas/core.toml`
and what is generated from it) is **unchanged**, so there is no schema ADR; the choices below are why.

1. **The tool must match, wherever a bundle is loaded.** The bundle's rules, limits and intents name a tool; `guard.toml` names the
   Guard's. A mismatch made every rule "not applicable" (Deferred D75). One function (`selfcheck::check_bundle_for`) refuses it,
   called by `load_bundle_bytes` (start, `POST /admin/policy`, rollback), by `Guard::new` for the store's active policy (which wins
   over a file that is not newer), by `reload` (a file whose tool differs from the policy in force changes nothing), and by
   `verify-bundle --config`. Its message never contains "takes effect at", which `Guard::new` reads as a policy not yet in force.
2. **Tripwires.** The owner asked that the whole class "looks healthy, protects nothing" be caught by enforcement, not one
   cause. From the loaded bundle, at runtime and without changing the schema, Guard derives for each per-call rule one call that must
   not be allowed, builds it as a request on the rule's own route, and runs it through the same route resolution (`classify`),
   the Guard's own tool, the built-in rule evaluator and the same fold of verdicts as a real call (`fold_evals`, shared with
   `decide`). The target rule's own verdict must be deny (hold for an approval rule), and the call as a whole must not come out
   allowed. Never dispatched, never saved, never reserved, never an approval, no evidence. What would need a write (limits, the
   intent ledger) is "not self-testable" and counted, not passed. A failure sets state that `/readyz`, the agent port (enforcing
   only) and `GET /admin/status` read; it clears only when a later run passes. Runs: start, reload, rollout and rollback, and
   `tripwire_interval_s`. Alternatives rejected: testing through the whole `handle_call` path with a dry-run flag (it writes
   decisions, evidence and telemetry in a dozen places; a flag there is a place for the next bug); exiting at start on a failed
   tripwire (a not-ready Guard keeps its admin port, so a good policy can be rolled out); refusing in watch mode (watching never
   blocks).
3. **Exact allowlists without a schema change.** A new field on `argument_allowlist` would have changed `core.toml`, the generated
   Rust, TypeScript and Python, the contract vectors and geometer-verify, which shares those codecs, and an older verifier would
   fail to decode a bundle that used it. The same meaning is already expressible: a `forbidden_call` with `unless` conditions is
   refused unless the field equals one of them (`calls::decide_call`, `exempt`). `"match": "exact"` compiles to that; `unless`
   is part of the rule digest, so the two forms are different rules. The spec's `schema` stays 1: `match` is additive, and a
   compiler from before it refuses the spec (`deny_unknown_fields`), so it cannot be read as a suffix rule. Costs: the rule reads as
   "forbidden unless" in a bundle (the coverage text and the refusal text were reworded for it), and the comparison is case-sensitive
   and on a top-level argument. Revisit with a typed field only if exactness is needed beyond text equality.
4. **Limit refusals tell themselves apart without breaking a client.** `guard.code` stays `refused_by_policy` and `retry` stays
   `no`; the specific cause is a new field, `guard.reason_code` (`limit_exceeded`, and `self_check_failed` for the self-check), with
   a structured `detail`. Making `code` itself `limit_exceeded` would break every client that tests `code == "refused_by_policy"`.
5. **Approval lifetime.** The compiler's range is 60 to 604800 s (the engine checks none; its arithmetic is now saturating). The
   Razorpay template holds a refund for the owner for six hours (it was fifteen minutes): an owner answering on WhatsApp is away for
   hours, and the wait runs from the hold.

Consequences: a Guard that can be started can also say, at any time, whether its policy would stop the calls it was written to
stop; the cost is one extra millisecond-scale evaluation per rule every five minutes and a Guard that is more willing to be
not-ready. The approvals relay and the runtime read `reason_code` and `detail` ([Guard for pathways](../guard-for-pathways.md)).
