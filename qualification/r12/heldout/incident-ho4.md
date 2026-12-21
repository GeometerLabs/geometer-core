# Held-out incident ho4 (1 October 2026)

The held-out report in this directory is the **second** attempt to run the six held-out entries. Read it with this
note.

- **What happened.** GCP run ho4 (on-demand VMs, runner commit 3c6c628, freeze `../freeze.json`, product 90fb1c8) wrote
  the one-time `started` marker for all six held-out entries between 11:24:33 and 11:24:42 UTC. Every entry then
  crashed at its first `geo` call with `FileNotFoundError: /work/geometer/target/debug/geo`, because the runner's
  held-out path did not build `geo` (the development path does). Each `finished` marker records exit 1 and no result.
- **What was not affected.** Geometer did not run on any held-out repository. No result file was written, and no
  output about these repositories was returned to or seen by the implementer. The harness had cloned them, then
  failed. Earlier attempts (ho1-ho3) never reached an entry and wrote no marker.
- **Decision.** On 1 October 2026 the owner chose one recorded rerun of the same six entries, with the same freeze
  and labels. The property the held-out split protects still holds: no product output from these repositories has
  informed any change.
- **Before the rerun.**
  - The six ho4 markers were archived under `gs://geometer-qual-brahma-447205/heldout-incidents/ho4/`.
  - The runner was fixed: the held-out path shares the development entry runner, and it builds, checks the freeze and
    records the start before any marker.
  - The fix was rehearsed end to end on GCP on one development entry (`qual.py heldout-rehearsal`, run hr1: py-itsdangerous, exit 0, result written, 110 s including the build).
  - A second failure of this kind will not be rerun.
