# ADR-0004: Host-owned environment lifecycle and reset receipts

Status: existing R3 implementation choice, documented retrospectively.
Recorded: 27 September 2026; no new live-environment qualification is implied.

## Context

Testcontainers supplies provisioning, but an environment started with `geo env up`
must outlive that command. A crashed process also cannot rely on container-handle
destructors for cleanup. Reset must account for multiple services and application
processes rather than treating one database reset as a complete trial reset.

## Decision

Use the Rust Testcontainers provider in
[geo-env runtime](../../crates/geo-env/src/runtime.rs), with logical service identities,
resource ownership labels and host reconciliation. Track pulled images through
[the image ledger](../../crates/geo-env/src/images.rs); cleanup never removes unrelated
resources or images. Preserve the user's remove-after-use policy for pulled images.

Fence application work, reset participating resources, recreate application processes
and verify declared projections before issuing a complete current-generation receipt.
A partial reset cannot permit a new trial. Targeted reset needs equivalence evidence;
recreation is the fallback, with construction-based verification reported distinctly.

## Consequences

Provisioning, state verification and host cleanup have separate responsibilities.
Recovery can inspect ownership after the original process dies. Opaque/external
state and nondeterministic projections remain limitations, not assumed reset success.
Provider handles alone are insufficient lifecycle authority. Cleanup policy also
means repeated cold image pulls; performance cannot silently override ownership rules.

## Evidence and reconsideration

[R3 cases](../../qualification/cases/r3.toml),
[live environment tests](../../crates/geo-env/tests/live_env.rs), and
[CLI lifecycle tests](../../apps/cli/tests/live_r3.rs). Add tool ledgers, callbacks and
agent memory through the same receipt contract. Revisit targeted resets or providers
only with actual equivalence/recovery evidence for the affected configuration.
