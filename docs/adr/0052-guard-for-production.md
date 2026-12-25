# ADR-0052: Guard for production

Status: **accepted; slices 1–15 and the 16a spike built** (28 October 2026; status updated the same day). Left: 16 (Geometer attacks Guard with its own engine; 16a found host changes are needed first), 17 (load and soak; quotes in the docs repo, spend needs the owner), 18 (signed image and binaries), 19 (approver sign-in and the approval webhook). Slice 20 (the public wording change) was decided by the owner on 25 December 2026, before the outside security review: **Guard is for production** ("Guard is for prod.", section 9). The order of work is in
[guard-production-slices.md](../design/guard-production-slices.md), which also holds the file-level detail. Owner
request, 28 October: "I also want Guard to be production capable." Builds on [ADR-0020](0020-guard-runtime.md),
[ADR-0039](0039-provider-qualified-guard-controls.md), [ADR-0040](0040-guard-review-and-policy-lifecycle.md) and
[ADR-0041](0041-guard-production-operations.md). Limits it would close or change:
[D07](../Deferred.md#d07--production-enforcement-and-anchored-evidence), [D23](../Deferred.md#d23--guard-limits-r15),
[D27](../Deferred.md#d27--shipping-guard-and-prove-limits), [D42](../Deferred.md#d42--provider-qualified-guard-control-limits-m3),
[D43](../Deferred.md#d43--guard-review-and-policy-lifecycle-limits-m4), [D44](../Deferred.md#d44--guard-production-operation-limits-m5),
[D52](../Deferred.md#d52--alpha-release-limits-adr-0049). Public wording stayed "development and staging" until the owner's
decision of 25 December 2026 (section 9). Paths are under `adapters/boundaries/guard/src/` unless they say
otherwise.

## Context

Guard is qualified on one Mac by the repository's own tests (gate R15 `locally_verified`, class `live_owned`). Checked in
the code on 28 October (main 06b58bbe):

| Limit | Where |
| --- | --- |
| One machine: processes share one SQLite file, and a store on a network filesystem is refused. One connection per process behind a mutex, `synchronous=FULL`, a 10 s busy wait | topology.rs:3-6, 37-51; store.rs:5-10, 70-71, 283-299 |
| One tool and one upstream per process; ports from a hash of the project id, so two projects can collide | config.rs:45-50; crates/geo-host/src/guard.rs:146-152 |
| HTTP/1.1 only: a plain listener, a thread per connection, no limit on connections, a new provider connection per call, the whole reply buffered | server.rs:2, 59-61, 90-97; gateway http.rs:5, 170; engine.rs:2151 |
| MCP: only POST is decided. GET and DELETE are forwarded buffered as plumbing, so a long-lived server stream does not pass. No stdio bridge (real-agents slice 8 is not built), no WebSocket | engine.rs:2577-2579, 2046-2058, 2104 |
| Provider key, notification secrets and an inline webhook secret are plain text in guard.toml; configuration comes only from a file | config.rs:51-54, 72-74, 170, 229-253 |
| `geo-guard run` parks with no signal handler, so as PID 1 it ignores SIGTERM. The supervisor restarts on exit only, never when hung. No start at login on Linux | main.rs:206-216; supervise.rs:162-182; crates/geo-host/src/guard.rs:1688-1694 |
| Health is inside `/admin/status`, which needs a token. No metrics or log shipping | admin.rs:51-55, 72; D44 |
| Three `GEO_GUARD_TEST_*` variables in the shipped binary abort the process or drop a reply | engine.rs:2138-2140, 2162-2164, 2169-2174 |
| A signed notification without `at_ms` skips the replay window | admin.rs:628-633 |
| Session ids carry only 4 random bytes | engine.rs:204, 312-314 |
| "Still in flight" compares this process's clock with a time another process may have written | engine.rs:1580-1583 |
| The clock high-water mark is shared, so a replica more than 5 s behind another refuses after a restart | store.rs:776-779; engine.rs:218, 367-371 |
| Settling an intent checks its state, not which attempt is writing | store.rs:983-1003 |
| Evidence is a file ledger beside the store, one chain per tenant, appends serialised by a file lock | evidence.rs:48-55; crates/geo-evidence/src/lib.rs:4-9 |
| Unsigned binary; latency measured once (29 ms p50, about 33 calls/s, loopback); no real provider exercised | D52; Explanation.md:3618-3627; D42 |

One correction to the brief. At-most-once across several agent workers **is** coordinated on one machine: two agents and
two Guard processes on one store dispatch an intent once (R15-recovery, R15-scoped-limits). Every replica derives the
same intent id (engine.rs:1484-1492), and the claim compares and sets on state and attempts (store.rs:1560-1587). What is
missing is a store that several machines share.

The workspace plan defers multi-host work until a deployment needs it (plan.md §9.3 M5, §14.4). This request is that
need. The plan's text has not been updated yet.

## Decision (proposed)

```
agents --HTTP/1.1, HTTP/2, MCP (HTTP; stdio through a local bridge)--> geo-guard x N, a Deployment behind a Service
geo-guard --one Postgres ledger: intents with leases and fencing tokens, an evidence outbox--> one ledger writer --> Prove
geo-guard --TLS, the provider key from a secret--> provider (only Guard may reach it)
operators --admin and approvals over a TLS port--> geo-guard;  probes --> health port;  telemetry --> OTel collector
SQLite stays the store for one machine. Binary, policy bundle and decision function are the same in both.
```

### 1. Deployment shapes

**What people see.** An image (`ghcr.io/geometerlabs/geo-guard:<version>`), a systemd unit, and Kubernetes and Compose
files. Guard reads its config from a file and its secrets from the environment. It stops cleanly and comes back when
killed or hung. With two or more replicas, an upgrade fails no call.

**Change.**
- **The image.** The static musl `geo-guard` from `tools/release/build-linux.sh`, on a pinned distroless non-root base,
  with a read-only root and state on a volume. Nothing is compiled in it, as with `Dockerfile.geo`.
- **Stopping.** `run` handles SIGTERM, as supervise.rs:139-143 does. It reports not ready, drains briefly, stops
  accepting and waits for calls in flight (up to the upstream timeout plus 2 s), then exits 0. A call cut by a hard
  kill stays `dispatched` and is reconciled as today.
- **Health.** A `health_listen` port with no token and no details.
  - `/healthz` succeeds only when the proxy port answers its reserved `/__geo` path, which is answered before the store
    is touched (engine.rs:502-504).
  - `/readyz` succeeds when a policy is active and the Guard is not draining.
  - Readiness deliberately ignores the store. During a store outage every replica answers with the declared fail
    policy, a plain error, instead of leaving the Service with no endpoints and the agent with "connection refused".
- **A shared gateway or a sidecar.** Same binary and config either way. **Recommended: a shared gateway**, two or more
  replicas per tenant behind a Service. The provider key lives in one place, egress is simple to restrict, and Guard
  upgrades apart from the agents. A sidecar is correct only with the shared Postgres store, or when the agent service
  has exactly one instance: two sidecars on their own SQLite would each have their own cap, kill switch and
  at-most-once record.
- **Where it runs.**
  - Kubernetes: Deployment, a proxy Service, a separate admin Service, probes, a grace period above the upstream
    timeout, a PodDisruptionBudget and NetworkPolicy. One replica on SQLite uses `Recreate`, and its files say an
    upgrade means a short outage.
  - Compose: `restart: unless-stopped` and `geo-guard health`.
  - systemd: `Type=notify` with a watchdog, `LoadCredential=` for secrets, and a user unit for start at login.
- **Configuration.** The file, with environment overrides for addresses, upstream, state and database URL. The mode is
  never taken from the environment: enforcing stays a reviewed change to the file (ADR-0040 §9).
- **Reload without restart** (SIGHUP or `POST /admin/reload`). Agents, approvers, secrets, timeouts and certificates
  change live. A change of mode, tenant, tool, address or store is refused in words as "needs a rolling restart".
  `Guard.cfg` (engine.rs:116) becomes a swappable snapshot. Policy rollout is already live (engine.rs:255-310).
- **Upgrade and rollback.**
  - Postgres schema changes go in two steps (add, then remove one release later), so versions N and N+1 run side by
    side. Today an older Guard refuses any newer store (ADR-0041 §2).
  - Rollback is the previous image, or a point-in-time restore plus the provider check in the runbook (§4).

**Risks.**
- A drain shorter than the agents' retries.
- A liveness check that touched the store would restart every replica during a store outage.
- One replica on SQLite has a short outage at each upgrade.
- NetworkPolicy cannot name hosts, so keeping agents from the provider needs agent pods with no egress.

**Evidence.** R13-guard-container, R13-guard-kubernetes and R13-guard-systemd (section 9).

### 2. State and coordination

**What people see.** Several replicas and several agent workers behave as one Guard: one cap, one kill switch, one
record per refund, one use per approval.

**Change.**
- **A store trait** over today's store, with SQLite (unchanged, one machine) and Postgres 16 or later.
- **Admission in Postgres** keeps the shape of store.rs:679-789. It reads the control row `FOR SHARE` (rollout, kill
  and rollback take it `FOR UPDATE`), then runs the existing conditional updates. It uses read committed with row
  locks, and retries a deadlock once.
- **One clock.** In Postgres mode, expiries, leases, windows and approval deadlines use the database's `now()`. The
  replica's own clock is for logs and provider skew only. The backward-step check becomes per replica.
- **Leases with fencing tokens on intents.**
  - A claim sets `fence = fence + 1` (today `attempts`, store.rs:1576) and `lease_until = now() + upstream timeout +
    margin`.
  - Writes about an attempt are conditioned on its fence; today they check state only (store.rs:983-1003). The
    attempt's owner writes with its own fence. Other writers compare the fence they read and also require
    `lease_until < now()`. These are the next caller marking an attempt unknown (engine.rs:1592-1600) and
    reconciliation (`apply_found`, engine.rs:1715). Every write keeps its existing state condition.
  - "In flight" becomes `lease_until > now()`, replacing engine.rs:1580-1583.
  - Background reconciliation takes a short lease per intent (`FOR UPDATE SKIP LOCKED`).
- **What fencing does not protect: the provider.** A replica whose lease ran out while its request was on the wire
  cannot recall it. At-most-once at the provider still rests on the key Guard derives from the intent, within the
  provider's declared retention, and on asking the provider before any repeat (ADR-0039 §5-6, engine.rs:1569-1708).
  Fencing keeps Guard's own record right; it does not stop a late request.
- **Agent workers.** The intent id comes from the contract's key fields, the tenant and the tool, never from the worker
  or the replica (engine.rs:1484-1492). Two workers retrying one refund through two replicas meet on one row. One claim
  wins; the other is held while the first is in flight, or refused with 409 (engine.rs:1948-1950).
- **Guard's own writes can be repeated safely.**
  - Ids get 16 random bytes.
  - Inserts keyed by decision id use `ON CONFLICT DO NOTHING`.
  - After a commit whose result was lost, the replica reads its decision back, and sends nothing unless it finds it.
- **Crash recovery is unchanged.** When a replica dies after its claim, the lease runs out. The next attempt asks the
  provider, and repeats only with a key that is still valid; otherwise it holds.
- **Database failover** is qualified only with synchronous replication. An asynchronous failover can lose the last
  admissions, and then at-most-once rests on the provider's key alone; the runbook will say so.

**Risks.**
- The two store implementations drifting apart. The whole suite runs on both.
- One cap is one counter, so calls under it are serial.
- Database latency is added to every call.
- Intents stay leased through a long store outage.

**Evidence.** R15-prod-race and R15-prod-store-outage, and the existing R15 suite on both stores.

**Spike (slice 16a, 28 October 2026).** Guard cannot be an actor Explore crashes without host changes: the host starts and kills
actors with a shell in their container (Guard's image has none), and an agent waiting on Guard is not "held", so the trial
never becomes quiescent. The smallest change is a header Guard stamps with the agent it serves, a "hop" the gateway
believes, and a crash that restarts the hop's container. Details in the slices file; slice 16 grows to about five days.

**Run (slice 11, 28 October 2026, locally).** R15-prod-race and R15-prod-store-outage pass with real processes at the specified
size; the GCP-runner runs, the kind rolling upgrade and toxiproxy are still to do.

**Built (slice 10, 28 October 2026).** The outbox is `evidence_outbox` (schema 4). A decision's entries ride the admission and
settlement transactions; a unique `(tenant, dedupe)` key keeps replicas from repeating a stage; each ledger entry links
to its outbox row (`rel = "outbox"`), which is how a writer that takes over finds the dead writer's last append. Entries
for approvals asked, controls and bypasses are written in a transaction of their own (not yet the same one).

### 3. Failure policy

**What people see.** The policy still says, for each operation and cause, whether to refuse, forward or hold. Agents get
one plain error shape: what happened, whether anything was sent, and whether trying again helps.

**Change.**
- **The declared per-operation, per-cause policy is kept** (`FailPolicyEntry`, contracts/schemas/core.toml:1260-1303).
  A cause with no entry is fail-closed.
- **Bundle verification refuses fail-open** for `store_unavailable` and `ledger_full` on operations bound to
  at-most-once or a limit, because those protections cannot hold without the store. Today fail-open there forwards with
  no decision record (ADR-0041, consequences). An unreachable provider or a refused certificate never fails open
  (upstream.rs:1-7), as now.
- **One time budget per call:** request head 10 s, evaluation `eval_timeout_ms`, store statement 2 s (today a 10 s busy
  wait), provider connect at most 5 s (upstream.rs:126), provider reply `upstream_timeout_ms` (default 30 s). Agents are
  told to wait at least the upstream timeout plus 2 s.
- **Backpressure.** A limit on calls in flight, per replica and per agent. Above it, Guard answers 503 with
  `Retry-After` and "Guard is busy; nothing was sent". Being busy is not a declared cause, so it never fails open.
- **Plain answers:**
  - store down: the declared action (a hold needs the store, so it refuses);
  - provider unreachable: "nothing was sent";
  - no reply after sending: "Guard does not know whether the provider acted; it will check before anything is sent
    again".
- **Fields added to today's replies** (engine.rs:2400-2437): `guard.code` (`denied`, `held`, `busy`, `unavailable`,
  `outcome_unknown`), `guard.sent` (`no`, `yes`, `unknown`), `guard.retry` (`no`, `after_seconds`, `after_approval`)
  and the decision id. MCP carries the same fields in a tool error.

**Risks.**
- Some bundles that load today would be refused, so the runbook needs a migration note.
- Agents that ignore `Retry-After`.

**Evidence.** R15-fail-policy and R15-ops-fail-policy on both stores, and R15-prod-upstream.

### 4. Protocols

**What people see.** HTTP/1.1 or HTTP/2 with TLS. Streams arrive as they are produced. MCP works over Streamable HTTP
and, on one machine, over stdio.

**Change.**
- **First, a TLS-terminating proxy in front:** Envoy, Caddy or nginx, open source, in the same pod or on the same host.
  It brings TLS, HTTP/2 and optional mTLS on the agent side. Guard trusts a forwarded identity only from that local
  proxy. It fixes neither connection reuse nor streaming.
- **Then, Guard's own transport:** hyper 1, tokio and rustls.
  - geo-guard may take these dependencies because it is an adapter, not a core crate. The gateway stays std-only
    (ADR-0020).
  - It gives HTTP/1.1 and HTTP/2 in both directions, pooled provider connections, streaming bodies, server
    certificates reloaded from files, and client certificates mapped to agent ids.
  - The decision code stays synchronous, on a blocking pool.
- **Streaming.** Guard decides before anything is sent and records how the call ended when the reply ends.
  - Replies of operations with an intent or a limit are still read in full, because settling needs the whole reply
    (small JSON in practice).
  - Other replies and server-sent events stream through.
  - A cut stream is an unknown outcome for a call that changes something.
  - Tool pins read `tools/list` event by event (today the whole body, pins.rs:61-62).
- **MCP Streamable HTTP.** The GET stream and DELETE pass through as streams, with the session header kept (today
  buffered, engine.rs:2577-2579).
- **stdio MCP.** `geo-guard mcp-stdio --config … -- <server>` replaces the server command in the agent's MCP config.
  - It decides `tools/call` with the HTTP MCP path, using the agent's credential from an environment variable.
  - The server's secrets go to the child process only.
  - It shares a relay with real-agents slice 8.
  - The agent could still start the server itself, unless the server's credentials live only with Guard.
- **WebSocket** is not planned; `Upgrade` is refused in words. **TLS out** is unchanged (ADR-0039 §2), plus an optional
  client certificate.

**Risks.**
- The transport rewrite touches every request. The handler keeps its `Request` and `Response` types and the suite runs
  under both transports.
- An HTTP/2 stream cancelled after sending is an unknown outcome.
- A front proxy might pass on identity headers it should strip.

**Evidence.** R15-prod-protocols, and R15-mcp-transport extended.

### 5. Identity, secrets and approvals

**What people see.** No secret is written in a config file. Each agent and approver has their own credential. Held
calls can reach people where they work, and whoever clicks is still checked by Guard.

**Change.**
- **Secrets.**
  - `${env:NAME}` and `${file:/path}` in `upstream_headers`, `notify_secrets` and the webhook secret. An error names the
    variable, never the value.
  - Secret managers reach Guard through their own injectors: Kubernetes Secrets, the CSI driver, Vault Agent,
    `LoadCredential`. Guard links no cloud SDK.
  - Under `profile = "production"` a literal secret is refused; otherwise status warns.
- **Agents.** Guard-issued bearer tokens, stored as hashes, with expiry and overlapping rotation (ADR-0040 §6,
  ADR-0041 §4). Added: optional mTLS identity. Later, on request: Kubernetes service-account tokens.
- **Approvers.**
  - Now: Guard-issued personal credentials, which must expire under `profile = "production"`.
  - Later: OIDC sign-in with any provider, including self-hosted Keycloak, mapped to approver ids. Coverage checks are
    unchanged.
  - Two-person approval stays in D43.
- **Sending held calls to people.**
  - Free: an outbound webhook.
  - Team plan (section 10): Slack and email with buttons.
  - Delivery is never authority (ADR-0040 §4). A click returns as a signed notification, which must now carry `at_ms`
    and a nonce used once.
- **Audit.** Admin actions are already evidence entries (admin.rs:121-595). Added: refused admin sign-ins with their
  source address, reads of approvals and exports, and a structured log line for each.

**Risks.**
- A leaked environment exposes secrets as a file would.
- A wrong OIDC setting could widen sign-in. Coverage is still checked by Guard.

**Evidence.**
- No secret value appears in errors, status or logs.
- A replayed or undated notification is refused.
- An approver with an expired credential cannot approve.

### 6. Observability

**What people see.** Dashboards and alerts for calls by outcome, added latency, held calls waiting, unknown outcomes and
their age, store and provider errors, fail-policy uses and bypass records.

**Change.**
- **Metrics.** Prometheus text on the health port, with OpenTelemetry names (`http.server.request.duration`,
  `geo_guard.decisions{outcome,operation}`, `geo_guard.unknown_outcomes`, `geo_guard.reconcile.backlog`, and so on).
  Labels carry no agent ids or arguments.
- **Traces.** One span per call, sent over OTLP/HTTP when an endpoint is set. `traceparent` goes to the provider only
  when configured.
- **Logs.** One JSON line per decision. Arguments appear only redacted.
- **Evidence for Prove.** Today evidence is written after the store, and a failure goes to the fallback log
  (evidence.rs:19-20). In Postgres mode:
  - each admission writes its evidence entries to an outbox in the same transaction;
  - one ledger writer, chosen through a Postgres advisory lock, drains the outbox into the existing file ledger, signs
    checkpoints and serves exports;
  - the result is one chain per tenant in today's format, so Prove and geo-verify are unchanged.

  Considered and not chosen: one chain per replica merged at export (a volume per replica, and a verifier that reads
  several chains), and the chain as a Postgres table (every call waiting on the chain head).

**Risks.**
- Evidence lags the decision by the writer's interval.
- The writer's volume is a single place, backed up with the anchor kept elsewhere.

**Evidence.** A collector receives the metrics and traces. A three-replica export verifies with geo-verify and contains
every admitted decision.

### 7. Performance targets

**What people see.** Published numbers for the latency Guard adds and the throughput of one replica, on stated hardware,
and a "busy" answer instead of slowing down.

**Today.** 29.0 ms p50, 39.0 ms p99 and about 33 calls/s on loopback (M1 Pro, SQLite), against 0.09 ms straight to the
provider (Explanation.md:3624-3627). The likely costs have not been profiled:
- one store connection behind a mutex (store.rs:70-71);
- `synchronous=FULL` (store.rs:294);
- evidence appends under a file lock;
- a new provider connection per call (gateway http.rs:170);
- a thread per evaluation (engine.rs:1114-1115).

**Proposed targets.** These are for the owner to accept and are not measurements. "Added" means through Guard minus
straight to the provider, at the same arrival rate, on 2 vCPU and 1 GiB per replica, with Postgres in the same zone and
TLS on both sides.

| Call | Target |
| --- | --- |
| With a full admission (an intent and a limit) | p50 ≤ 10 ms, p99 ≤ 50 ms added, at 200 calls/s per replica |
| With nothing to admit, or while watching | p50 ≤ 3 ms, p99 ≤ 15 ms added |
| Three replicas | at least 2.5× one replica, except calls that share one cap |
| Above the in-flight limit | a 503 within 5 ms, never a growing queue |

**Method.**
- `examples/guard_bench.rs` gains a fixed arrival rate (so a slow reply cannot hide later ones), HDR histograms, TLS,
  Postgres, MCP, a 20 ms provider and a 2 s provider.
- 2 minutes of warm-up, then 10 steady minutes. Raw numbers go in `qualification/perf`, with the hardware named.
- Soak: 24 hours at half rate, with a replica killed and Postgres restarted every hour. After the first hour, memory
  grows less than 10%, file descriptors do not grow, and the ledger verifies.

**Risks.**
- The targets are set before the new transport exists.
- Cloud measurements are noisy, so several runs are made and the median is reported.

**Evidence.** R13-guard-load and R13-guard-soak.

### 8. Security

| Threat | Today | Proposed |
| --- | --- | --- |
| Bypass: an agent reaches the provider directly | Not seen; only keeping the provider key away from agents closes it. Provider events about records Guard never sent are reported (webhook.rs:100) | The key exists only in Guard's secret. The shipped NetworkPolicy gives agents no egress. A periodic sweep of the provider's records reports any Guard did not send |
| Tampering with rules | Bundles are content-addressed and verified again on load; an optional digest pin (engine.rs:255-275) | Bundles are signed by the reviewer's key and checked against keys in the config. Guard's database role changes bundles only through rollout |
| Replay of approvals | Exact-call, used once, checked again at use (store.rs:706-716). An undated notification skips the age check (admin.rs:628-633) | `at_ms` required, a nonce kept, admin traffic over TLS off loopback |
| Ledger tampering | Hash chain, signed checkpoints, anchors kept elsewhere (ADR-0021, ADR-0037). The decisions table can be edited | The same chain, fed from a transactional outbox. Anchors copied off the machine on a schedule. The writer's key kept in a secret |
| Test hooks in production | `GEO_GUARD_TEST_*` abort the process or drop a reply (engine.rs:2138-2174) | Built only with a `test-hooks` feature that release builds never enable, plus a release check |
| Running out of resources | Unbounded threads, 16 MiB bodies (gateway http.rs:10), a 10 s store wait | In-flight limits, a smaller body limit, short store timeouts |
| Colliding ids | 4 random bytes per session (engine.rs:204) | 16 bytes |

**Signing and supply chain.**
- Linux binaries and the image are signed with Sigstore cosign (open source) from the release workflow, with an SBOM
  (ADR-0019's licence and notice gate) and SLSA provenance. macOS signing stays U21.
- Base images are pinned by digest, with `cargo deny` and an advisory check.
- Who signs is an owner decision.

### 9. Qualification before any claim changes

**Owner decision, 25 December 2026: "Guard is for prod."** Guard is sold and used in production. The public words
"development and staging", "not qualified for production traffic", "alpha" and "preview" go where they describe Guard.
This replaces the rule written here before, that no public sentence changes until every case below passes. It passes no
case and adds no claim: what is still open stays open, Guard is never called production-qualified, certified or audited,
and where limits are listed the docs say that Guard protects only the calls that go through it, that an outside company
has not reviewed it and that no result of a long load test is published.

A qualification statement still needs all of these to pass on the release revision:

| Case (proposed) | Gate, class | What it shows |
| --- | --- | --- |
| R15-prod-engine-attacks-guard | R15, live_owned | Geometer tests Guard with its own engine (details below) |
| R15-prod-race | R15, live_owned | 3 replicas, 8 agent workers, Postgres, 10,000 refunds, 10% of replies lost, a replica killed every 30 s: one provider effect per intent, no cap exceeded, every approval used at most once. This is R15-scoped-limits' two-replica test, scaled up |
| R15-prod-store-outage | R15, live_owned | Postgres stopped, paused and cut off (toxiproxy), and a synchronous failover: the declared policy applies, nothing is sent on an unknown commit, everything settles afterwards |
| R15-prod-upstream | R15, live_owned | A provider that is down, slow or half-open, and Guard saturated: plain errors, 503 when busy, no exhaustion, unknown outcomes reconciled |
| R15-prod-protocols | R15, live_owned | HTTP/2, TLS in, mTLS, SSE and MCP streams, stdio through the bridge |
| R13-guard-container, -kubernetes, -systemd | R13, live_owned | A clean stop, a restart after a kill or a hang, a rolling upgrade and a rollback with no call failing outside the declared policy, a reload |
| R13-guard-load, -soak | R13, live_owned | The section 7 targets, measured. The soak runs on the GCP runner; its cost is confirmed with the owner first |
| R15-provider-real-test-mode (exists) | R15, live_owned | Owner action: Stripe test keys. The lost-acknowledgement, duplicate, changed-amount, concurrent and derived-key scenarios against the real API, compared with the stand-in, with webhooks through Stripe's CLI |
| R15-guard-external-review | R15, independent | Owner action, paid: an outside review of the threat model, admission, authentication, approvals and the image, with a penetration test of the admin endpoints |

**How R15-prod-engine-attacks-guard works.**
- **Setup.** A project whose agent sends its payments calls to a Guard container, with Geometer's controlled gateway
  between Guard and the provider stand-in.
- **Faults Explore offers.**
  - Between Guard and the provider (ADR-0013, ADR-0028): a lost reply, a lost request and a lost acknowledgement.
  - Between the agent and Guard: a lost reply.
  - A crash and restart of Guard: ADR-0028's `+crash`, with Guard as the actor held at a call.
  - Two agents working on one task.
  - New host faults: a paused store, and a slow or refusing provider.
- **Pass condition.** At-most-once, the cap and the approval rule hold in every explored schedule, or the outcome is the
  declared hold or refusal. The stand-in's own ledger is the oracle.

**The wording of a qualification statement** names exactly what was qualified. For example: "Guard is production-qualified for
HTTP/1.1, HTTP/2 and MCP Streamable HTTP tool calls on Linux containers (x86_64, arm64) under Kubernetes, Docker Compose
or systemd, with PostgreSQL 16 or 17 and up to three replicas, at up to N calls per second per replica adding at most
X ms at p99 on the measured hardware, for refunds on Stripe in test mode. Guard protects only the calls that go through
it." Anything not named there is not covered by the statement. The support matrix and the claims register change in the
same pass.

### 10. Free and paid

The workspace plan records the owner's decision of 28 October (professional-quality.md:421-428): self-hosted production
Guard is part of the free product. Team adds approvals sent to people (Slack, email), a hosted ledger across services and
shared history. The options, stated neutrally:

| | A: self-hosted production Guard is free (recorded) | B: production Guard is in Team |
| --- | --- | --- |
| Product line | "Free forever, nothing held back" stays true | Free stays development and staging. The container is open, so the line is only how it is deployed, which a user can cross alone |
| What Team sells | Routed approvals, a hosted ledger and anchors, shared history, perhaps approver sign-in | The runtime, plus those |
| Support | Free production users rely on community support | Paying users expect support terms |
| Adoption | More deployments, more real-world evidence for section 9 | Fewer deployments, each better known |
| Engineering | Everything in sections 1-9 ships in the free binary; Team features are separate services | A licence switch in the binary, at odds with the open container |

Three places in that plan still contradict the decision:
- line 53: "Not in this plan: production Guard";
- decision 10, line 203: "Team is shared review and production Guard";
- line 433: the Plans card line has not been changed yet.

Still open: whether OIDC sign-in for approvers is free or Team.

## Consequences

- Guard gets a second store and a shared deployment. The one-machine runbook stays valid for SQLite.
- The owner's request supersedes plan.md §9.3 M5 and §14.4 ("multi-host only for a demonstrated need"). The plan should
  say so; it is not edited here.
- Bundle verification gets stricter. Some existing bundles would be refused, with the reason in words.
- Release builds stop obeying the test variables. R15-recovery, R15-provider-semantics and the real-provider script
  build with the `test-hooks` feature.
- New dependencies go into geo-guard only: a Postgres client, then hyper, tokio and OpenTelemetry. Core crates do not
  change.

## Owner decisions

1. Confirm the 28 October free and paid line, and fix the three rows above. Recommended: confirm A.
2. Accept the section 7 targets, or give a design partner's.
3. Choose who signs the Linux binaries and the image: cosign keyless through the GitHub organisation, or a key you hold.
4. Approve the spending: the external review, and the soak runs on the GCP runner.
5. Provide Stripe test-mode keys.
6. Decide whether OIDC approver sign-in is free or Team.

## Reconsider when

- A design partner deploys differently: another store, or a service mesh that already does TLS and identity.
- A provider needs WebSocket.
- Postgres is the bottleneck at the targets.
- The integration with durable-execution engines and provider SDKs (professional-quality.md:244) is chosen instead.
