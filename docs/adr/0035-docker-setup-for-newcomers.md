# ADR-0035: Getting Docker ready for people who have never used it

Status: accepted, 13 October 2026 (owner's decision during a hands-on review: "if the person doesn't have docker, we
should make this install it if needed", with Colima via Homebrew chosen as the default). Implemented in
`crates/geo-host/src/docker_setup.rs`, the routes `GET /api/docker` and `POST /api/docker/setup` in
`crates/geo-host/src/open.rs`, `apps/web/src/screens/DockerCard.tsx`, and a call to `adopt_runtime_env` at the start
of `apps/cli` and `apps/desktop`.

## Context

Every check runs in containers. Without a running container runtime a check stopped with "Docker is not installed (or
is not on your PATH) …", and nothing in the workspace helped further. The product is meant for people who may never
have used Docker, including managers. Installing software on someone's computer is a serious step, and Docker Desktop
has licence terms that require a paid subscription in larger companies (the integrations rule: open source freely,
paid only with approval).

## Decision

1. **One action, chosen from what is on the computer** (`plan_for`, a pure function): Docker ready, nothing to do;
   Docker Desktop installed and stopped, start it (`open -a Docker`); Colima installed and stopped, start it;
   nothing installed on macOS with Homebrew, install Colima and the Docker command line (`brew install colima docker`)
   and start Colima; anything else (no Homebrew, an unknown runtime, Linux), plain instructions only.
2. **Shown before it runs.** The page shows the exact commands. Nothing runs until the person presses the button, and
   the host refuses an action that is not the one it would offer now (the situation may have changed).
3. **Never administrator rights.** No `sudo`, no system settings. Linux gets instructions.
4. **Followed like a check.** The action runs in the background with plain phases, its output kept, and ends only when
   `docker version` answers (up to three minutes).
5. **Runtimes outside the usual places are found.** At process start, if no `DOCKER_HOST` is set and no standard
   socket exists but Colima's does, `DOCKER_HOST` points at it (the container library does not look there); if
   `docker` is not on PATH but Homebrew's or Docker Desktop's folder has it, that folder is added. Each check runs in
   a new worker process, so a runtime installed while the workspace is open is found by the next check.

## Consequences

- A person without Docker on a Mac with Homebrew gets from "not installed" to a running check with one confirmed click.
- The install path itself was not run end to end during development (this machine already has Docker Desktop, and
  uninstalling it to test was out of the question); the decision logic and the refusal of a stale action are tested,
  the commands are Homebrew's and Colima's documented ones.
- Colima's default virtual machine (2 CPUs, 2 GiB memory) may be small for large projects (Deferred D38).

## Reconsider when

- Colima's install or start commands change, or Homebrew is not the usual way people install it.
- People without Homebrew are common among users (then consider downloading Colima's release directly, as the local
  model setup does for Ollama).
