# Wrapping Agents & Tools with Geometer (`G3` & `geo/2`)

Keep real upstream credentials (Stripe, Razorpay, SIEM, database, ERP) inside **`geo-guard`**, never inside the AI agent container. Give the agent only a short-lived Guard token so a compromised prompt or hallucinated HTTP call cannot bypass policy.

## 1. MCP Servers (`geo mcp wrap` & `geo-mcp-relay`)

Zero code changes when your agent talks to tools via MCP (`.mcp.json`, `.cursor/mcp.json`, `.vscode/mcp.json`).

### Wrap and switch modes locally
```sh
# 1. Preview changes (read-only; writes nothing)
geo mcp wrap

# 2. Apply after explicit human confirmation (or use `npx @geometer/init`)
geo mcp wrap --write

# 3. Inspect discovered tools and read/write classifications
geo mcp tools

# 4. Route a server through Guard (start with mode = "shadow" in guard.toml, then promote to "enforce")
geo mcp mode orders guard --config ./guard.toml

# 5. Undo byte-for-byte at any time
geo mcp unwrap --write
```

### Standalone `geo-mcp-relay` in `.mcp.json`
```json
{
  "mcpServers": {
    "payments-mcp": {
      "command": "geo-mcp-relay",
      "args": ["--charter", "./geometer.charter.yaml", "--mode", "guard", "--", "npx", "-y", "@stripe/mcp"],
      "env": {
        "GEOMETER_GUARD_URL": "http://127.0.0.1:8080",
        "GEOMETER_CREDENTIALS_FILE": "./secrets/agent/credentials.env"
      }
    }
  }
}
```
Note: `shadow` mode records what Guard *would* have held or blocked, and intentionally does **not** reach `G3`. Promote to `enforce` explicitly (`geo guard promote --confirm-production`) after reviewing shadow logs.

## 2. Python (`geometer-guard-client` — `@guarded_tool`)

Zero-dependency Python 3.11+ client (`geometer-sdk/agent-sdk/guard-client-python`). Works directly with LangGraph, Google ADK, and plain Python functions while preserving `inspect.signature` and type annotations.

```python
from geometer_guard_client import create_guard_client
from geometer_guard_client.orchestrators import (
    ApprovalRequiredInterrupt,
    GuardBlockedError,
    GuardUnknownError,
    guarded_tool,
)

guard = create_guard_client()  # reads GEOMETER_CREDENTIALS_FILE or env vars

@guarded_tool(
    guard=guard,
    tool_name="refund.create",
    # For LangGraph, pass interrupt_fn=langgraph.types.interrupt
)
def create_refund(order_id: str, amount_cents: int, reason: str) -> dict:
    """Issue a customer refund for an order."""
    return call_refund_backend(order_id, amount_cents, reason)
```

Fail-closed error handling:
- `ApprovalRequiredInterrupt`: HTTP `202 Held` — pauses workflow until a human approves the exact canonical SHA-256 payload digest.
- `GuardBlockedError` / `GuardDeniedError`: HTTP `403` — non-retryable refusal (by policy or approver).
- `GuardUnknownError` / `GuardOutcomeUnknownError`: HTTP `504` or `guard-outcome: unknown` — **never retry** (`retryable = False`); reconcile against `action.system_of_record` or escalate to an operator.

## 3. TypeScript (`@geometer/guard-client` — `createGuardClient` & Temporal)

Zero-dependency ESM client (`geometer-sdk/agent-sdk/guard-client`). Automatically reloads rotating credential files on `401`, polls HTTP `202` approvals strictly before `expires_at_ms`, and throws non-retryable errors on denial or unknown outcomes.

### Direct client call
```ts
import {
  createGuardClient,
  GuardDeniedError,
  GuardOutcomeUnknownError,
} from "@geometer/guard-client";

const guard = createGuardClient({
  credentialsFile: process.env.GEOMETER_CREDENTIALS_FILE,
});

try {
  const res = await guard.razorpay("/v1/payments/pay_123/refund", {
    method: "POST",
    body: { amount: 20000, receipt: "order-42" },
    receipt: "order-42",
    onHeld: ({ approval, expiresAtMs }) => {
      console.log(`Held for approval ${approval} until ${new Date(expiresAtMs).toISOString()}`);
    },
  });
  console.log("Completed:", res.data, "replayed:", res.replayed);
} catch (err) {
  if (err instanceof GuardDeniedError) {
    // Non-retryable policy or approver denial
  } else if (err instanceof GuardOutcomeUnknownError) {
    // Never blindly retry; reconcile with system of record or escalate
  } else {
    throw err;
  }
}
```

### Temporal TypeScript worker interceptor
```ts
import {
  createTemporalGuardInterceptor,
  awaitApprovalSignal,
  computeActionPayloadHash,
  GuardBlockedError,
  GuardHeldError,
  GuardUnknownError,
} from "@geometer/guard-client";
```
Register `GuardBlockedError`, `GuardHeldError`, and `GuardUnknownError` as non-retryable Temporal error types so workflow retry policies never re-send blocked or unknown mutations.

## 4. Go (`geotemporal` Runtime Guard & `geoadapter` Stdio `--adapter`)

Pure Go standard-library module (`github.com/GeometerLabs/geometer-sdk/go`, zero external dependencies).

### Runtime Guard in Go Temporal (`geotemporal`)
- `GuardClient.Check` / `GuardActivity`: evaluates each consequential call through `geo-guard` before executing side effects.
- `AwaitApprovalSignal`: pauses on `geometer.approval.<approvalID>` and verifies the approval's SHA-256 payload hash in constant time before resuming.
- `Interceptor`: wraps Temporal worker activities with non-retryable `*BlockedError`, `*HeldActionError`, and `*UnknownOutcomeError`.

### Zero-Docker Exploration with `geoadapter` (`geo/2` stdio `--adapter`)
Implement the `geoadapter.World` interface (`Reset`, `Offers`, `Step`, `Observe`) and serve it over framed stdio with `geoadapter.NewServer(world).Serve(os.Stdin, os.Stdout)`.

```sh
# 1. Build your Go geo/2 adapter binary (or try geometer-sdk/go/cmd/example-adapter)
go build -o ./bin/my-adapter ./cmd/my-adapter

# 2. Explore faults, minimize the first violation, and save a portable replay bundle (no Docker)
geo explore --adapter ./bin/my-adapter --shrink --save-replay ./witness.json --json

# 3. Replay the exact witness bundle against your adapter
#    NOTE: exits 0 when failure IS reproduced, 1 when NOT reproduced!
geo replay --adapter ./bin/my-adapter --bundle ./witness.json --json
```
