# ADR-0041: Guard production operations on one machine

Status: accepted, 18 October 2026 (plan package M5, Guard parts; gates R15 and R13). Implemented in
`adapters/boundaries/guard` (`topology.rs`, `backup.rs`, `supervise.rs`, the store, the configuration, the engine and
the admin port; `examples/guard_bench.rs`), `crates/geo-host/src/guard.rs` and the `geo guard` CLI. Evidence:
[guard-ops.toml](../../qualification/cases/guard-ops.toml) (class `live_owned`). Explanation:
[section 41](../Explanation.md#41-guard-production-operations-m5). Runbook: [guard-runbook.md](../guard-runbook.md).
Limits: [Deferred D44](../Deferred.md#d44--guard-production-operation-limits-m5). Builds on
[ADR-0024](0024-shipping-guard-and-prove.md), which shipped Guard without supervision or state versions.

## Context

Guard shipped as a program with no supervision, no state versions, no backup, no credential rotation other than
editing the configuration, and fail-policy gaps listed in D23 (an unreachable or damaged store, an evaluator that
panics, clock rollback and skew, a full disk). The plan asks to declare the qualified topology (one host if that
is what is qualified), prevent unsupported shared-filesystem use, exercise those failures, and measure latency.

## Decision

1. **Declared topology: one machine.** One or more Guard processes on one machine share one SQLite store on that
   machine's disk. A store on a network filesystem (NFS, SMB, AFP, WebDAV, sshfs and the like, by the
   filesystem type statfs or /proc/mounts reports) is refused at open with a plain message; multi-host
   coordination is not added (plan 9.3: only for a demonstrated need).
2. **State versions.** The store carries `PRAGMA user_version` (4 after M5), migrated in one immediate transaction
   on open; a newer store is refused, never misread. The configuration carries `schema` (2); absent means 1 and is
   read as before; `geo-guard migrate-config` writes the number, keeps the earlier file and says what the upgrade
   means; a newer configuration is refused.
3. **Fail-policy gaps** become declared causes (contract `FailCause`): `store_unavailable` (unreachable or damaged;
   the last policy read is kept in memory so its declaration still applies; a hold needs the store, so it refuses;
   fail-open forwards and records the bypass in the fallback log), `evaluation_failed` (a panic in the evaluator is
   caught and answered at once), `clock_untrusted` (the clock went back more than `clock_tolerance_ms`, default 5 s,
   behind the high-water mark the admissions keep in the store). A damaged store (integrity check at open) is
   refused with the fix. A provider whose `Date` differs by more than five minutes is recorded and shown. A
   free-space floor (`min_free_mb`, default 64) applies the declared `ledger_full` policy before anything is written.
4. **Rotation without downtime.** Issued credentials (M4) can overlap; a credential written in the configuration is
   retired in the store (`/admin/credentials/retire-static`, at once or after an overlap); `geo guard rotate-admin`
   and `rotate-agent` do the sequence (issue, check, save, retire) while Guard keeps serving.
5. **Backup and restore with verification.** `POST /admin/backup` (running; this process's evidence appends are held
   back for the copy), `geo-guard backup` (stopped) and `geo guard backup` write a consistent store copy (`VACUUM
   INTO`), the evidence files, a signed anchor taken first, the pack up to it and a manifest of digests, and check
   the pack with geo-verify (`geo_verify::verify_pack`, the code of the shipped `geo-verify`). `geo-guard restore`
   (stopped Guard only) checks every digest, keeps the current files, opens the restored store and verifies the
   restored ledger against the backup's anchor. geo-evidence is used, not changed.
6. **Supervision.** `geo-guard supervise` runs the Guard as a child and starts it again with exponential backoff
   (1 s to 60 s, reset after five healthy minutes), records restarts in `supervisor.json`, and stops the child on
   SIGTERM. `geo guard start --supervise` uses it. The start-at-login item (a LaunchAgent running the supervisor) is
   written only with `--confirm`, into `$HOME`, and never loaded by Geometer. The default `start` is unchanged.
7. **Measured, not promised.** `examples/guard_bench.rs` measures p50/p95/p99 latency and throughput on this
   machine with the method in its header; the numbers are published as a measurement with the hardware.
8. **A runbook** for deploy, operate, rotate, back up, restore, upgrade and roll back on one machine.

## Consequences

- An older Guard cannot open a newer store or configuration: rolling back the software means restoring the backup
  taken before the upgrade (the runbook says so).
- Fail-open for an unreachable store forwards calls with no decision record at all (only the fallback log); it is
  available because it is declared, and the default stays fail-closed.
- The clock check refuses calls after a large backward step until the clock passes the high-water mark again (or
  the declared policy says otherwise); a deliberate clock change needs the operator to know this.
- A restore loses what the Guard admitted after the backup; effects made since must be checked at the provider.

## Reconsider when

A second machine is needed (then a networked store or a coordination service, and a new qualification of
reservations, fencing and approvals across machines); a secret store is required for the provider key; Linux or
Windows service units are asked for; latency requirements are stated by a customer.
