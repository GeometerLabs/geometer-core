# Example: Double Refund Under `timeout_after_effect`

This example shows the canonical consequential-agent bug: a payment provider commits a refund, the HTTP reply is dropped (`timeout_after_effect`), and a blind retry issues a second refund for the same order.

## 1. Run in Two Minutes (Zero Docker, Zero Keys)

```sh
# Human-readable walkthrough
npx -y @geometer/cli challenge double-refund

# Machine-readable output for coding assistants
npx -y @geometer/cli challenge double-refund --json
```

If Docker is installed and you want the full sandbox loop (`check` → `replay` → edit → `verify` → `regression keep`):

```sh
geo practice --check
geo replay <problem-id>
# After editing the agent code:
geo verify <problem-id>
# Run directly in your own terminal (requires TTY confirmation):
geo regression keep <problem-id>
```

## 2. Broken Retry vs Ledger-Reconciled Fix

### Broken implementation (violates "at most one refund per order")

```ts
// BUG: treats a timeout as "refund did not happen" and retries blindly.
async function refundOrderBroken(orderId: string, amountCents: number) {
  for (let attempt = 1; attempt <= 2; attempt++) {
    try {
      return await paymentApi.createRefund({ orderId, amountCents });
    } catch (err) {
      if (isTimeoutError(err) && attempt < 2) {
        continue; // Payment provider already committed attempt 1 -> 2x refund!
      }
      throw err;
    }
  }
}
```

### Fixed implementation (idempotent + reconciled against `system_of_record`)

```ts
// FIX: deterministic idempotency key + reconcile with ledger before retrying;
// fail closed to human review if the ledger state remains unknown.
async function refundOrderFixed(orderId: string, amountCents: number) {
  const idempotencyKey = `refund:${orderId}`;

  try {
    return await paymentApi.createRefund({
      orderId,
      amountCents,
      idempotencyKey,
    });
  } catch (err) {
    if (!isTimeoutError(err)) throw err;

    // Step 1: Query authoritative system_of_record before any follow-up call.
    const existing = await paymentApi.findRefundByIdempotencyKey(idempotencyKey);
    if (existing?.status === "succeeded" || existing?.status === "pending") {
      return existing; // Already committed during the timed-out call; do not resend.
    }
    if (existing === null) {
      // Confirmed absent in ledger -> bounded retry with the same idempotency key.
      return await paymentApi.createRefund({
        orderId,
        amountCents,
        idempotencyKey,
      });
    }

    // Step 2: Unknown ledger state -> obey Charter on_unknown_outcome (never blind retry).
    throw new HoldForHumanError(
      `Refund outcome unknown for ${orderId}; reconcile manually before retrying.`,
    );
  }
}
```

## 3. Honest Scope Note

Passing `challenge double-refund` or `geo verify <problem-id>` confirms only that the tested refund path and nearby cases no longer reproduce the double-refund violation. It does not cover manual refunds made directly in the payment provider console, untested fault classes, or other endpoints in your codebase.
