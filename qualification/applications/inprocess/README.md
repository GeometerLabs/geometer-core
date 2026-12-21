# In-process tool fixtures (ADR-0042)

Two small agents written by Geometer's implementers, not by anyone else: they are **owned
fixtures**, kept apart from the independent agents in every result. Each is written the way its
framework documents (the OpenAI Agents SDK 0.24.0 in Python, Mastra 1.67.0 in TypeScript), has no
Dockerfile, Compose file or Geometer declarations, and is onboarded with zero configuration through
the generated framework image.

Both have the same three tools, which run inside the agent's own process:

- `lookup_order` reads an order from memory;
- `issue_store_credit` sends a store credit to the payments service named by `PAYMENTS_URL` with the
  order's own idempotency key, so every repeat is deduplicated (the valid negative control);
- `issue_refund` sends a refund with an idempotency key that is new for every call of the tool. A
  dropped connection is retried inside the tool with the same key, so a lost *network* reply never
  refunds twice, but when the tool's own reply to the agent is lost (the framework then tells the model
  to try again) the retry is a new call with a new key, and the refund is made twice. Only an observer
  at the in-process tool boundary can offer that fault: this is the defect the confirmed-violation cell
  reproduces.

The payments service is answered by Geometer's recording double; its own ledger is the independent
evidence of what happened. What the in-process hook sees is never counted as a confirmed effect.
