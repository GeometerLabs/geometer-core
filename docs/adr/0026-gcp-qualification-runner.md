# ADR-0026: A remote qualification runner on GCP Cloud Batch

Status: accepted, 30 September 2026 (stream G2). Implemented in `tools/gcp/`; one small edit in `tools/geo-qual/src/run.rs`
(platform labels). Measured on a smoke run only (R1 plus `R7-live-lost-ack`); no full run yet.

## Approval, scope and guardrails (the owner's decision)

The owner approved paid GCP use for Geometer qualification and evaluation runs in project `brahma-447205`, region
`us-central1`, on spot VMs, at an estimated $2-6 per full run. VMs are deleted after every run. Anything beyond that (GPUs,
always-on services, much higher spend) needs a new approval. Resources (`tools/gcp/bootstrap.sh`): bucket
`geometer-qual-brahma-447205` (30-day lifecycle), Artifact Registry repository `geometer-qual`, service account
`geometer-qual@` (bucket objectAdmin, repository writer, batch.agentReporter, logging.logWriter). The semantic bench's
resources are not touched. Guardrails enforced in code (`planner.py`, tested in `test_gcp.py`):

- `maxRunDuration` above the longest case timeout of the task plus setup, and never below 9000 s. The brief said 7200 s;
  four cases have 14400 s and one 10800 s, so the bound is derived per task (twice the expected time, at least the longest
  timeout plus 1800 s), not a constant and not the sum of timeouts.
- Parallelism default 8, hard cap 16. The project's `IN_USE_ADDRESSES` quota is 8 and every VM needs an external address
  (GitHub, npm and crates.io); a NAT would be a new resource, so 8 VMs run at a time.
- Explicit 100 GB boot disk; all VMs and jobs labelled `purpose=geometer-qual`; jobs deleted by `qual.py cleanup`.
- A spend estimate (expected and worst case) is printed by `plan`/`submit`, and `--yes` is required to submit.

## Decisions

1. **Only `git archive <commit>` leaves the machine** (uploaded as `runs/<id>/source.tar`, names checked against private
   paths). Never a working tree, a Geometer home, donor checkouts or anything under `random/`.
2. **Placement is a manifest** (`case_placement.toml`): every case is `gcp` or `local` with a reason for locals; a case not
   listed is refused. A test scans each gcp case's command, the `tools/` scripts it reaches (imports included) and the
   corpus manifests they read for markers of the owner's private checkout, macOS, Ollama and donor material. 132 cases run
   on GCP, 14 stay local: the three authorized-app cases and `R12-onboarding-parity` (ticket-booking-system, which must never be
   uploaded), `R8-model-local-measure`, `R10-desktop-smoke`, the six macOS release cases R13 (hdiutil, codesign, macOS-only
   `build.sh`), and `R0-clean-build-without-donors` and `R0-donor-recovery` (donor material, git working tree).
   `tools/gcp/local_shard.sh` runs the locals under the shared live lock.
3. **One runner image** built by Cloud Build (toolchains only: Rust 1.96.1 with both musl targets, Node 26, Go 1.27, JDK 21,
   zig for the musl gateway, Playwright 1.63 Chromium, Docker CLI and the `docker compose` plugin). Its tag is a hash of the
   Dockerfile. The plugin matters: geo normalizes Compose files with `docker compose config`; without it the first smoke run
   saw no services and failed. Cloud Build logs go to Cloud Logging because, with a user service account, `--gcs-log-dir`
   needs `storage.buckets.get`, which the bootstrap roles do not include (no role was added).
4. **Docker**: Batch `batch-debian` VMs run a real daemon (pointed at `mirror.gcr.io`); the runner container gets the
   socket, host networking and `/work` mounted at the same path, so bind mounts geo makes resolve on the daemon. The
   commit is unpacked at `/work/geometer`; HOME, TMPDIR and CARGO_HOME are under `/work`.
5. **Sharding**: cases are bin-packed by their last recorded duration into at most 8 tasks, each running its cases
   serially (one live environment per VM); each case uploads only its new evidence run directory. R12: one entry per unit,
   packed the same way; ticket-booking-system is local.
6. **geo-qual labels its host**: manifests gain `platform.runner`, `source_commit`, `source_tree` and `os_release` next to
   `os`/`arch` (additive keys of a free map). The VM has no real history, so it indexes the archive (`git add -f -A`) and
   requires `git write-tree` to equal the commit's tree. The collector refuses any run whose platform is not linux/x86_64 on
   a `gcp-batch` runner, or whose recorded commit or tree differs, or whose files do not hash, and installs nothing then.
   The ledger can say "macOS arm64 locally; Linux x86_64 on GCP; not independent".
7. **Held-out entries (built, never run)**: `qual.py heldout` needs `--yes --once` and a valid freeze, runs one on-demand VM
   per repository with `maxRetryCount 0`, and each task creates `gs://<bucket>/heldout/<id>.started` with
   `if_generation_match=0` before the repository begins. An existing marker means refused, never rerun; a marker without a
   `finished` record is incomplete. The freeze check diffs against the frozen product commit, so this path uploads a `git bundle`
   of the commit's history (monorepo only) instead of an archive: the coordinator should confirm that before the run. Markers
   live in the bucket, whose 30-day lifecycle would delete them: record them in the tree when the run happens.
8. An optional cached prebuild (`--prebuild`, `target/` and the cargo registry in GCS, keyed by commit and image) exists but
   is off by default: the whole workspace compiled in 104 s on 8 vCPUs and the restore took 18 s.

## Consequences

- Requalification wall time drops from serial hours on the Mac to roughly the longest shard, for an estimated $2-3.
- Linux x86_64 evidence is a different platform from the claimed macOS arm64 and is not independent evidence; gates keep
  their platform gaps. Wall-clock costs and budgets measured on a VM are comparable only with the recorded hardware.
- The runner reaches the internet (corpus fetches, npm, Docker Hub via mirror); cases that need a private checkout cannot run.

## Reconsideration triggers

Spend above about $6 a run; quota increase (more parallel VMs); a NAT or private network (needs approval); Windows or arm64 Linux cells.

## Addendum, 12 November 2026: the geometerlabs account

The owner moved cloud jobs to the geometerlabs account: nothing runs in `brahma-447205` (another account) any more. The tools in `tools/gcp` have no default project; every command that calls gcloud needs `GEO_GCP_PROJECT` set to a geometerlabs project and refuses `brahma-447205`. The bucket, service account and Artifact Registry repository are made in that project by `tools/gcp/bootstrap.sh`, with the same least-privilege rules as above. Which geometerlabs project to use is the owner's choice (a separate project for qualification keeps it apart from `geometerlabs-prod`). The owner chose `geometerlabs-qual` on 12 Nov 2026 (linked to the same billing account as `geometerlabs-prod`); bootstrap ran there the same day. A new project's CPU quota may be lower than the old one's: check it before the first full run.
