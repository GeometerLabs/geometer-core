# ADR-0055: The fleet service: heartbeats in, alerts out from outside the builder's server

Status: **accepted and built** (3 November 2026, owner's go on the implementation plan): the heartbeat contract, the store, the alert rules, the log, webhook and mail notifiers, the admin endpoints and command line, and a Dockerfile that was written and not built. Nothing is deployed or hosted; hosting needs the owner's yes. What is left is in [Deferred D70](../Deferred.md#d70--fleet-service-appsfleet-what-it-does-not-do-3-november-2026). Code: `apps/fleet`. Plan: workspace [implementation plan](../../../docs/plans/implementation-plan.md), section 1 (architecture), B9a (section 3) and section 6 (hosting: "Alerts" and "Data").

## Context

- Builders self-host Geometer's deploy bundle (decision 5): the agent runtime, one Guard per service and the record, for each client shop. If that server dies, nothing on it can raise the alarm. The plan therefore has the bundle send a heartbeat to Geometer, and Geometer alert the builder (and, in Phase 1, the founder) from outside the server when heartbeats stop, a Guard stops or reports not ready, or failures spike.
- The plan's hosting table says Geometer **never receives customer data**: heartbeats carry counts, versions and health only. That is a promise to builders and to the customers of their clients, and it will appear in public material, so it has to hold by construction and not by the sender's good behaviour.
- Geometer's own services are to be small TypeScript apps in `monorepo/apps/` (plan, "Where the code lives"). This is the first: heartbeat and alerts now; licences (B13), the crash-test runner and the module registry later.
- The deploy bundle (agents repo, next) is the other half of the contract, so the contract has to be exact enough to build against.
- The runtime's `/status` (agents repo, `pathways/bookings/server/runtime.ts`) already reports counts only. The client-agent part of the heartbeat follows it.

## Decisions

1. **The service is `apps/fleet`.** It is a TypeScript app that Node 26 runs directly by type stripping, with no npm dependencies (`node:http`, `node:sqlite`, `node:crypto`, `node:tls`), so there is no build step, no lockfile and nothing to patch. It has its own `package.json` (`"private": true`) and is not in the root workspaces, which hold only `contracts/ts`. The name is `fleet` rather than `heartbeat` because it will also hold licences and the module registry; "the fleet" is what it watches. Tests use `node --test`.
2. **One heartbeat endpoint with a closed schema.** `POST /v1/heartbeat` with a per-deployment bearer key. The body has a fixed list of fields at every level; anything else is refused with 400.
   - **Every text is a strict format** (an id, a version, a UTC time or a fixed choice), at most 64 characters, and may not look like an email address (`@`) or a phone number (seven or more digits in a row with at most a space, dot, dash or bracket between them). A sentence does not fit an id, so message text has nowhere to go.
   - **Every number is a whole number from 0 to 999,999.** A 7-digit phone number cannot pass as a count.
   - **Lists and bodies have size limits** (100 agents, 16 Guards per agent, 16 booking states, 128 KB).
   - **A refusal names the path and the rule, never the value or an unknown field's name,** and a refused body is neither logged nor stored. The service keeps a copy rebuilt field by field from the checked values, not the text that arrived.
   - **The shape follows the runtime's `/status`:** tasks pending and failed, bookings by state, plus `up`, `ready`, `last_step_age_s`, each Guard's `ready`, `mode`, `killed` and `held_calls`, and counts of steps and errors since the last accepted heartbeat. The exact field list is in `apps/fleet/README.md`, and `test/readme.test.ts` runs the README's example through the checker.
   - **The version of the contract is in the URL** (`/v1/`). A change that adds a field is a `/v2/` with its own checker, because the closed schema means an older service refuses the newer body; that is intended.
3. **Keys are random, shown once and stored only as a SHA-256 hash.** A deployment key is `gfk_` plus 256 random bits; the admin token is `gfa_` plus 256 random bits. A fast hash is enough because there is no password to guess. The key identifies the deployment, and the body's `deployment_id` must equal it (403 otherwise), so one builder's key cannot report for another's deployment. Rotating a key replaces the hash at once.
4. **Liveness is judged by the time the service received a heartbeat,** never by the sender's `sent_at`, so a server with a wrong clock cannot hide a dead one or raise a false alarm.

5. **One SQLite file (WAL) holds everything.** Deployments with the key's hash, the builder's contact and a founder-copy switch; the latest heartbeat per deployment and per client agent; one counts-only sample per agent per heartbeat and a slim heartbeat log, both pruned after 7 days; incidents (pending, open, closed, with times); an outbox of alerts; and settings. Closed incidents are kept 90 days. A fast `synchronous = NORMAL` is enough: every row is replaced by the next heartbeat or found again by the next evaluation.
6. **Rules are separate from incidents.** `rules.ts` says which problems exist now from the stored data and the time; `alerts.ts` turns that into incidents and alerts. There are nine rules and every threshold is in the config:
   - the plan's seven: a server quiet for more than 3 minutes, a client agent missing from the heartbeat, a runtime not ready, a Guard not ready or killed, failed tasks rising, pending tasks above N for M minutes, and a stuck runtime (pending tasks and a large last-step age);
   - one more, `errors_spike`, because "failure spikes" is in the plan's alert row and errors since the last heartbeat show a provider outage before any task has failed for good.
7. **An incident alerts once when it opens and once when it recovers.**
   - **One live incident per key.** The key is rule, deployment, client agent and Guard, and a partial unique index allows one live incident per key, so "once" survives a restart.
   - **Grace periods, kept in the incident row.** A problem must last 60 seconds before the first alert and stay away 120 seconds before "recovered"; one that returns inside the grace is the same incident and says nothing. Both are config settings. A quiet server is exempt from the first, because its limit is already a wait.
   - **A quiet server is one alert.** Its agents' and Guards' rules are not evaluated and their open incidents wait, because their numbers are stale.
   - **A restart does not alarm.** After a restart, a quiet server is reported only once this service has itself listened as long as the limit.
   - **Failed tasks are a running total.** They open on a rise within a window and close after no rise for the window; a total that falls is a reset, not a recovery.
   - **A client agent removed on purpose** is closed quietly by `agent forget`, without a "recovered" alert. A deployment that has never sent a heartbeat is not reported.
8. **Alerts are sent from an outbox, in the same transaction as the incident.** A failed notifier is tried again after 30 s, 1, 2, 5, 15, 30 and 60 minutes, then given up on with the reason kept. One notifier failing never holds back another, and "opened" always goes before "recovered" for the same notifier.
9. **The texts are plain, short and ASCII.** They name the deployment, the client agent and the Guard, say what was seen and when, and say what to check first. They never say "safe" (a test checks every text), because a heartbeat can show a problem but its absence proves nothing. Times are written in a configured IANA zone.
10. **Notifiers are pluggable, and secrets are files.** `log` is the default. `webhook` posts JSON, optionally signed with an HMAC over the exact body. `smtp` is a small client over TLS from the first byte (465) or STARTTLS (587), with AUTH PLAIN or LOGIN, so an ordinary mail account with an app password works at no cost. It never sends a password before the connection is encrypted, never turns certificate checking off (a private certificate authority is trusted with `ca_file`), and refuses an address with a line break in it. No password, signing secret or secret address is ever inline in the config. WhatsApp alerts come later through the same WhatsApp provider the bundle uses; the seam is `Notice.to` and `notify/create.ts`.
11. **Admin endpoints use a separate token, also stored only as a hash.** `GET /v1/deployments` and `GET /v1/incidents` show counts and status and no contact, key or hash. Because the token is a hash, a command makes it: `admin token`, which is not among the commands first asked for. The other commands are `serve`, `deployment add|key|set|list`, `agent forget` and `incidents`.
12. **The Dockerfile is for a non-root, read-only container.** Alpine with a pinned Node tag, the code owned by root, data only on a `/data` volume, the config and the secret files mounted read-only. It was written and not built or run. The service does not terminate TLS; it is put behind the host's HTTPS.

## Consequences

- A builder, or a bug in the bundle, that tries to include a customer's number, name or words gets a 400 that says which field, and the heartbeat is lost for that minute. The bundle's sender must treat 400 as a defect to be fixed, not retried.
- A change to what the heartbeat carries is a decision, an ADR and a bundle release together.
- The bundle needs two running totals the runtime does not yet expose (steps finished, step attempts failed) to fill `since_last`. That is bundle-side work in the agents repo.
- The closed schema refuses a version string with seven or more digits in a row (for example a date-based build number). The README says to use a short build hash instead.

- The service is a single process. If it is down, no alerts are sent, so it needs an independent monitor before the first live client (Deferred D100).
- A test-only self-signed certificate and key for localhost are committed under `apps/fleet/test/fixtures` for the fake mail server. They protect nothing.

## Source and evidence

114 tests (`cd apps/fleet && npm test`, under a second) with a fake clock, a fake SMTP server and a local webhook server, plus a by-hand run of `serve` with a heartbeat accepted and a refused one (a phone number and a message field) answered without the values. Local evidence only: no gate in `qualification/status.toml` changes, and nothing ran on a host.

## Reconsideration triggers

- The bundle needs a field the schema does not have (a second pathway whose `/status` differs).
- The phone heuristic refuses a legitimate id in the field (it is deliberately blunt). Loosen the specific field's format, never the unknown-field rule.

## Addendum 1: a daily summary per shop, kept 13 months (3 November 2026)

Status: **accepted and built** (the owner asked for it). Code: `apps/fleet/src/daily.ts`, `days.ts`, and the `daily` table in `store.ts` (schema 2). Words for people: the README's "Daily summary". Nothing is deployed.

### Context

- The service keeps per-minute samples for 7 days and incidents for 90. Three things need longer, and a smaller grain:
  - **the shop's monthly report** ("your agent was running 99.8% of this month");
  - **billing:** Geometer charges a fee per live shop per month, and live shops are counted from heartbeats, so "this shop was live on these days" has to outlive a week;
  - **the owner's own numbers:** live shops over time.
- The privacy line of the heartbeat contract does not move: the summary is built only from heartbeats the service already accepts, and nothing new is accepted from the sender.

### Decisions

1. **One row per (day, deployment, client agent)** in a `daily` table, clustered by day (`WITHOUT ROWID`, primary key `day, deployment_id, agent_id`), so each minute's writes land together and a month or a prune is a range. The day is the calendar day in the configured `timezone` (Asia/Kolkata), so it ends at 18:30 UTC. Rows hold counts only: minutes heard, up and ready, guarded, enforcing and live; steps and errors summed from `since_last`; the largest pending and failed counts; incidents opened; the pathway, its version and the bookings by state as of the day's last heartbeat.
2. **Updated by every accepted heartbeat, in the same transaction** (an upsert), so there is no nightly job and a restart loses nothing. It starts empty; nothing is backfilled.
3. **Minutes are counted, not heartbeats.** A minute is a UTC clock minute of the time the service **received** the heartbeat (never `sent_at`). A row remembers the last minute it counted and counts a minute only if it is later, so two heartbeats in a minute, or one that arrives out of order, add no minute; the first in a minute decides its flags. Steps and errors are deltas, so every heartbeat adds its own. A minute with no heartbeat is not counted.
4. **One stated exception: a jumped minute.** A sender that sends every 60 s lands in a clock minute twice, or skips one, by a fraction of a second. Counted by clock minute alone, a healthy server would lose about 0.1% to 0.3% of its minutes, as much as the uptime reported. So when a shop's heartbeat arrives 90 s or less after its previous one (a missed send would make it 120 s), the one minute between them is counted too, as up, guarded, enforcing or live only if both heartbeats said so, and only on the same day. This goes beyond "a minute with a heartbeat", so it is written in the README next to the rule, named (`BRIDGE_MS`) and tested.
5. **The live-day rule is exact and written once** (the README quotes the sentence in `daily.ts`, and a test checks it): *a shop is live on a day when it had at least `live_day_min_minutes` (60) minutes that day with the runtime up and ready and every Guard in enforce mode; a shop with no Guard is never live.* Shadow-mode Guards are testing, not live. The two conditions must hold in the same minute, so `minutes_live` is its own column (two separate counts could not give the intersection). The rule is applied when a day is read, so changing the setting re-judges stored days; changing what counts as a live **minute** would apply from the day it ships.
6. **At least one Guard** is part of "guarded", "enforcing" and "live": with none, "every Guard" would be vacuously true and a shop with no Guard would look protected.
7. **Incidents** are counted when they open, on the day they were first seen (the day `/v1/incidents` shows), for the client agent they are about, or for every agent of the deployment when they are about the server as a whole (it went quiet). A day with an incident and no heartbeat still gets its row, with no minutes. They must not be summed across shops.
8. **Kept for the current month and the `daily_retention_months` (13) whole months before it,** cut at local midnight on the 1st, in the existing hourly prune pass. Every month kept is whole; the most kept is 14 calendar months, never fewer than 13 full months of history. The 7-day samples and 90-day incidents are unchanged. `agent forget` keeps the days, because billing history must survive it.
9. **Read through two admin endpoints and two commands:** `GET /v1/daily` and `daily` for a shop's days; `GET /v1/months` and `month` for one row per shop (days live, uptime percent, steps, errors, incidents, pathway version, deployment) and the totals. Uptime is the shop's up-and-ready minutes over the minutes from its first heartbeat, or the month's start if that was before it, to the month's end (to now while the month is going), rounded down to one decimal so one minute down never reads 100.0. The answers carry the live-day rule they used.
10. **"Live shops this month" was read as live on the last whole day of the month** (the month's last day, or yesterday while it is going), next to "live on at least 1 day" and "live on 15 or more days". The three are named for exactly what they count (`live_on_last_day`, `live_1_day`, `live_15_days`), so the owner's other reading is a rename.

### Consequences

- About 166 bytes a row measured (a file of 365,000 rows, after `VACUUM`): about 61 MB for a year of days for 1,000 shops, and about 70 MB at the most retention keeps. A month report for 1,000 shops took about 150 ms.
- A shop that is forgotten with `agent forget` (and perhaps heard from again) is measured from the start of its first day in the month, because the service's record of its first heartbeat is gone or new; one that leaves mid-month is measured to the month's end, as there is no "left on" date (Deferred D70).
- Changing `timezone` moves the cut for days written afterwards; days already written keep their dates.
- The live minute counts a Guard that is not ready or is killed as live if it is in enforce mode. `minutes_guarded` shows those minutes; narrowing the rule is a decision for billing (D100).
- Evidence: 174 tests in `apps/fleet` (116 before), with a fake clock: minutes once, the local midnight boundary at 18:30 UTC, a quiet server, shadow against enforce, the 59/60 line, the jumped minute (a sender 250 ms slow for 8 hours loses none; a missed send is not bridged), incidents on the day they opened, pruning on both sides of the month boundary, a month worked out by hand, the endpoints, the commands, the whole service started from a config, and the README quoting the rule. Local evidence only; no gate changes.

## Addendum 2: backup health in the heartbeat, two optional fields and three rules (4 November 2026)

### Context

The deploy bundle makes an age-encrypted nightly snapshot and runs a weekly restore drill, and records both in its own status files. Fleet refused any field it did not know, so a failed drill, or a snapshot that had stopped, could only be seen on the server itself, which is the server that cannot raise an alarm if it dies (plan B9a: the heartbeat needs two optional fields so a failed drill alerts from outside).

### Decisions

1. **Two optional fields per agent, inside `/v1/`:** `backup_age_s` (a count) and `drill` (`{age_s, ok}`). Decision 2 above says an added field would be `/v2/`, because the closed schema makes an older service refuse a newer body. This is an exception made while no fleet is hosted: nothing older exists to refuse the new body. A newer fleet accepts every older bundle, because the fields are optional. **After the first hosted fleet, a new field is `/v2/` again,** and fleet must be deployed before a bundle that sends these fields, or every heartbeat is refused with 400.
2. **Ages in seconds, not times.** A count is capped at 999,999 so that a phone number cannot pass as one; a time in milliseconds would need that cap lifted, and a time as text trips the phone-number check. An age also needs no trust in the server's clock (decision 4), and 999,999 seconds (about 11.5 days) is above both limits. The configuration refuses a limit of 999,999 seconds or more, because it could never be crossed.
3. **Three rules, all per client agent:** `backup_stale` (no good snapshot for more than 36 hours: one missed night and some slack), `drill_failed`, and `drill_stale` (no drill for more than 8 days: one missed week and a day). A failed drill that is also old is one alert, `drill_failed`: running the drill again clears both. The rules are judged even when the runtime is down.
4. **Absent never alerts.** An older bundle sends neither field, and a bundle that has not yet made a snapshot or run a drill leaves them out.
5. **Billing is untouched.** The daily summary and the live-minute flags do not read these fields; a failed drill is its own alert, never "not ready".
6. **The alert texts say what is likely wrong and the one step**, naming commands the bundle has (`geometer backup now`, `geometer status`, `geometer backup drill`, `geometer apply --watch`).

### Consequences

- Twelve rules, not nine. The two limits are config settings (`snapshot_stale_after_s`, `drill_stale_after_s`).
- A bundle whose first snapshot has never succeeded is silent until one does (Deferred D100).
- `GET /v1/deployments` shows the two fields for an agent that sent them.
