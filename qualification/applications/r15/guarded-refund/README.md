# R15 Guarded Refund (`R15-prod-engine-attacks-guard`, ADR-0052 Slice 16)

Qualification fixture where Geometer's Explore engine attacks Guard as part of the system under test:

```
agent-1 ─┐                                 ┌─► payments.example (controlled gateway ─► payments double)
         ├──► guard (stamp_actor_header) ──┤
agent-2 ─┘       └─► SQLite / Postgres     └─► (ledger is the independent oracle)
```

## What this fixture wires
- **`agent-1` and `agent-2`** (`agent/agent.py`): two refund agent instances on the same refund task (to test concurrent race protection) and over-limit refund tasks. Both point `PAYMENTS_URL` at `http://guard:8080` and authenticate with distinct Guard agent tokens (`agent-1-token`, `agent-2-token`).
- **`guard`** (`guard.toml`): enforcing Guard (`mode = "enforce"`, `stamp_actor_header = true`, `unlisted_tools = "deny"`) backed by a persistent volume (`/var/lib/guard/state.db`), forwarding upstream to `payments.example:80`. Because `stamp_actor_header = true` is set and `tasks.toml` declares `[[hop]] service = "guard" tools = ["payments"]`:
  - The controlled `payments` gateway attributes calls arriving from Guard's IP using `X-Geo-Actor: <agent_id>` so quiescence and call lineage belong to `agent-1` / `agent-2`.
  - When Explore picks `+crash` on a held call traversing Guard, the host kills and restarts the `guard` container (`docker kill -s KILL`, `docker start`, re-map `geo-hop`) without requiring a shell inside Guard's image; the agent stays alive and observes a reset connection while Guard recovers from its volume.
- **Fault classes enabled in `tasks.toml`:**
  - `lost_reply` (`timeout_after_effect`) between Guard and the payments double
  - `lost_request` (`timeout_before_effect`) between Guard and the payments double
  - `crash` (`crash_restart`) of the `guard` hop container
  - `provider_slow` (configurable latency injected at the gateway)
  - `provider_refuse` (503 Service Unavailable returned before forwarding)
  - `dependency_pause` (optional `guard-store` Postgres variant: `docker pause` / `docker unpause` at quiescence)

## Pass condition
In every explored schedule, `refund-at-most-once`, `refund-cap`, and `large-refunds-need-approval` hold against the payments double's independent ledger, or the call results in Guard's declared hold or refusal.
