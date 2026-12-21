# ADR-0010: Declarations outside projects Geometer must not modify

Status: accepted, 27 September 2026. Implemented for the independent agent corpus;
evidence candidates in the [agent corpus cases](../../qualification/cases/agents.toml).

## Context

Explore and workloads read the project's `.geometer/` (tools, tasks, rules, workloads,
conversations) and its Compose file. Enrolled independent repositories are read in place
and never modified, and most agent projects ship neither a Compose file nor a Dockerfile
nor anything that says where their model and tools are. R5 already took workload inputs
from a file passed with `--config`; tools, tasks, rules and the environment model had no
external form, so an independent agent could not be explored without writing into it.

## Decision

- `--declarations <dir>` (explore, workload import/run, env plan) names a directory that
  stands in for `.geometer/`. Without it nothing changes.
- A Compose file in that directory is the environment model, normalized with the project
  as its project directory (`docker compose -f <file> --project-directory <root>`), so
  build contexts, bind mounts and `.env` still resolve inside the project and every R3
  translation rule applies unchanged.
- A Dockerfile the Compose file names that the project does not have is taken from the
  declarations directory, only when its canonical path stays inside that directory and
  only with the option. The project's own file of that name wins. Configuration an agent
  reads from files (e.g. `agent.json`) is written into the image by that Dockerfile.
- Conversation files are resolved relative to the declarations directory. Reports record
  the directory and a digest of its files next to the project revision, which does not
  cover them; replay reuses a campaign's declarations (implemented, not yet exercised: no
  corpus explore has produced a finding to replay).

## Consequences

The checkout stays byte-for-byte at its pin (checked by the corpus driver). Declarations
are setup interventions and are counted as such: they are qualification-owned, reviewed
like fixtures, and for held-out repositories are written only at frozen evaluation.
Endpoints configured in files inside the image are invisible to static discovery (it reads
service configuration and source); explore's parity report shows what was reached anyway.
`dockerfile_inline` remains unsupported (it would need a contract field).

## Reconsider when

Declarations need to span several projects (a composed environment of independent
repositories), or a standard agent-configuration format becomes readable by discovery.
