//! Sandboxed terminal sessions (architecture §3.1, plan R2 `geo shell`).
//!
//! The session controller is host-owned so the CLI and Desktop share it.
//! Policy (measured in R0/R2 probes): the interactive shell is the sandbox's
//! main process, running under `script` so the transcript is recorded inside
//! the sandbox. Disconnecting a client (killing `docker attach`) leaves the
//! shell and everything it started running; reconnecting re-attaches to the
//! same shell. Only `stop` ends the session, removing the container and every
//! process in it. A transcript is discovery evidence, never a workload.

use crate::docker::{self, LABEL_HOST, LABEL_KIND, LABEL_PID};
use crate::home::Home;
use crate::sandbox::{CreateSpec, Limits, Sandbox};
use anyhow::{Context, Result, bail};
use geo_contracts::*;
use geo_discover::{discover, snapshot_files};
use std::path::Path;
use std::process::Command;

pub const DETACH_KEYS: &str = "ctrl-\\";

/// Every command typed in the session's bash, recorded explicitly (never
/// parsed from the PTY transcript): `<exit status>\t<cwd after>\t<history
/// line>` in /geo/session/commands, appended after each command by
/// PROMPT_COMMAND. A shell without PROMPT_COMMAND (plain sh) records nothing,
/// and promotion says so. Recording is evidence for `geo shell promote`; a
/// session is still not a workload until promoted.
pub const COMMANDS: &str = "/geo/session/commands";
const RECORD_COMMANDS: &str = r#"mkdir -p /geo/session /workspace
cat > /geo/session/record.sh <<'GEOEOF'
__geo_s=$?; __geo_h=$(HISTTIMEFORMAT= history 1); [ -n "$__geo_h" ] && printf '%s\t%s\t%s\n' "$__geo_s" "$PWD" "$__geo_h" >> /geo/session/commands; unset __geo_s __geo_h
GEOEOF
export HISTFILE=/geo/session/history HISTCONTROL= PROMPT_COMMAND='. /geo/session/record.sh'
"#;
// bash must keep the terminal on stderr: with stderr redirected it is not
// interactive (no prompt, no history, no PROMPT_COMMAND).
const START_SHELL: &str = "if command -v bash >/dev/null 2>&1; then GEO_SH='bash -l'; else GEO_SH=sh; fi; if command -v script >/dev/null 2>&1; then exec script -q -f -c \"$GEO_SH\" /geo/session/transcript.log; else exec $GEO_SH; fi";
const NS: &str = "sessions";

#[derive(Debug, Clone)]
pub struct SessionInfo {
    pub id: String,
    pub container: String,
    pub root: String,
    pub record: SandboxSession,
    /// Workspace digest inside the sandbox when the session started.
    pub start_workspace: String,
    pub state: String,
}

fn encode(s: &SessionInfo) -> Vec<u8> {
    let mut m = std::collections::BTreeMap::new();
    m.insert("container".to_string(), Value::str(&s.container));
    m.insert("root".to_string(), Value::str(&s.root));
    m.insert("record".to_string(), Value::Bytes(s.record.encode()));
    m.insert("start_workspace".to_string(), Value::str(&s.start_workspace));
    m.insert("state".to_string(), Value::str(&s.state));
    Canon::encode(&Value::Map(m))
}

fn decode(id: &str, b: &[u8]) -> Result<SessionInfo> {
    let Value::Map(m) = <Value as Canon>::decode(b)? else { bail!("session record is not a map") };
    let st = |k: &str| match m.get(k) {
        Some(Value::Str(s)) => Ok(s.clone()),
        _ => Err(anyhow::anyhow!("session field {k}")),
    };
    let Some(Value::Bytes(rec)) = m.get("record") else { bail!("session record missing") };
    Ok(SessionInfo {
        id: id.into(),
        container: st("container")?,
        root: st("root")?,
        record: SandboxSession::decode(rec)?,
        start_workspace: st("start_workspace")?,
        state: st("state")?,
    })
}

pub struct CreateOptions {
    pub image: Option<String>,
    pub limits: Limits,
}

/// Start a discovery session for the project at `root`.
pub fn create(home: &Home, root: &Path, opts: &CreateOptions) -> Result<SessionInfo> {
    let root = root.canonicalize()?;
    let decisions = crate::run::load_decisions(home, &root)?;
    let graph = discover(&root, &decisions)?;
    let image = opts
        .image
        .clone()
        .or_else(|| graph.modules.first().map(|m| m.toolchain.image.clone()))
        .unwrap_or_else(|| "debian:bookworm-slim".into());
    let files = snapshot_files(&root)?;
    let main = vec!["sh".to_string(), "-c".into(), format!("{RECORD_COMMANDS}{START_SHELL}")];
    let sb = Sandbox::create(CreateSpec {
        host_id: &home.host_id,
        kind: "shell",
        owner: "session",
        image: &image,
        // A discovery session may install dependencies interactively; its
        // network is open and recorded as such (campaigns are not).
        network: NetworkPolicy::Open,
        mode: SessionMode::Discovery,
        limits: opts.limits.clone(),
        root: &root,
        files: &files,
        revision: graph.revision.clone(),
        main,
        tty: true,
        pull_ledger: Some(&home.pull_ledger()),
    })?;
    let start_workspace = sb.workspace_digest()?;
    let record = sb.session_record();
    let id = sb.id.clone();
    let container = sb.persist();
    let info = SessionInfo {
        id: id.clone(),
        container,
        root: root.to_string_lossy().into(),
        record,
        start_workspace,
        state: "active".into(),
    };
    home.store.put_kv(NS, &id, &encode(&info))?;
    home.store.event(None, "session_started", &format!("{id} image {image} revision {}", graph.revision.digest))?;
    Ok(info)
}

pub fn get(home: &Home, id: &str) -> Result<SessionInfo> {
    let b = home.store.get_kv(NS, id)?.with_context(|| format!("no session {id}"))?;
    decode(id, &b)
}

pub fn list(home: &Home) -> Result<Vec<SessionInfo>> {
    home.store.list_kv(NS)?.iter().map(|(k, v)| decode(k, v)).collect()
}

/// Whether the session's container still exists and runs.
pub fn is_running(s: &SessionInfo) -> bool {
    docker::run(&["inspect", "-f", "{{.State.Running}}", &s.container]).map(|o| o.trim() == "true").unwrap_or(false)
}

/// The command that attaches a terminal to the session's shell. The caller
/// runs it on a TTY (the CLI inherits the user's terminal; Desktop runs it on
/// a PTY). Killing it disconnects without ending the session.
pub fn attach_command(s: &SessionInfo) -> Command {
    let mut c = docker::docker();
    c.args(["attach", &format!("--detach-keys={DETACH_KEYS}"), &s.container]);
    c
}

/// Run a non-interactive command inside a live session (used by tests and by
/// Desktop for status probes); processes it starts stay owned by the session.
pub fn exec(s: &SessionInfo, argv: &[&str]) -> Result<String> {
    let mut a = vec!["exec", "-w", crate::sandbox::WORKSPACE, s.container.as_str()];
    a.extend_from_slice(argv);
    docker::run(&a)
}

pub struct RevisionStatus {
    pub changed: bool,
    pub start: String,
    pub now: String,
}

/// Compare the workspace now with the session start. Edits inside a session
/// create a new revision; they are recorded, never silently folded into the
/// original one.
pub fn revision(home: &Home, id: &str) -> Result<RevisionStatus> {
    let s = get(home, id)?;
    let now = workspace_digest(&s)?;
    let changed = now != s.start_workspace;
    if changed {
        home.store.event(None, "session_revision_changed", &format!("{id}: {} -> {now}", s.start_workspace))?;
    }
    Ok(RevisionStatus { changed, start: s.start_workspace, now })
}

pub(crate) fn workspace_digest(s: &SessionInfo) -> Result<String> {
    let prune: Vec<String> = geo_discover::SKIP_DIRS.iter().map(|d| format!("-name {d} -prune -o")).collect();
    let script = format!(
        "cd {} && find . {} -type f -print0 | sort -z | xargs -0 -r sha256sum",
        crate::sandbox::WORKSPACE,
        prune.join(" ")
    );
    let out = docker::run(&["exec", &s.container, "sh", "-c", &script])?;
    use sha2::Digest as _;
    let mut h = sha2::Sha256::new();
    for l in out.lines() {
        let Some((hash, path)) = l.split_once("  ") else { continue };
        h.update(path.trim_start_matches("./").as_bytes());
        h.update([0]);
        h.update(hash.as_bytes());
        h.update([b'\n']);
    }
    Ok(format!("sha256:{}", hex::encode(h.finalize())))
}

/// Stop the session: keep its transcript as discovery evidence, then remove
/// the container and every process it owns.
pub fn stop(home: &Home, id: &str) -> Result<Option<Digest>> {
    let mut s = get(home, id)?;
    let transcript = docker::docker()
        .args(["exec", &s.container, "cat", "/geo/session/transcript.log"])
        .output()
        .ok()
        .filter(|o| o.status.success())
        .map(|o| o.stdout);
    let digest = match transcript {
        Some(t) => {
            // Credentials typed into commands are not kept (the same detector
            // as promotion; heuristic, see the R5 ledger).
            let mut text = String::from_utf8_lossy(&t).into_owned();
            for tok in crate::promote::secret_tokens(&text) {
                text = text.replace(&tok, "${redacted}");
            }
            let d = home.store.publish(text.as_bytes(), "session_transcript_discovery_only")?;
            home.store.put_kv("session_transcripts", id, d.as_str().as_bytes())?;
            Some(d)
        }
        None => None,
    };
    docker::run(&["rm", "-f", "-v", &s.container]).ok();
    // The session's image, if Geometer pulled it, is kept for the next session or check while the disk
    // has room, and otherwise removed; `geo gc` removes it either way.
    let ledger = home.pull_ledger();
    if geo_env::images::ledger_entries(&ledger).contains(&s.record.image) {
        geo_env::images::release_after_run(&[s.record.image.clone()], Some(&ledger));
    }
    s.state = "stopped".into();
    home.store.put_kv(NS, id, &encode(&s))?;
    home.store.event(None, "session_stopped", id)?;
    Ok(digest)
}

/// Remove containers owned by this host that no live owner claims: stopped
/// or unknown sessions, and run sandboxes whose creating process is gone.
/// Containers without this host's label are never considered.
pub fn gc(home: &Home) -> Result<Vec<String>> {
    // Stuck check workers first (A3): while one lives, its containers count as owned and the records stay locked.
    let mut removed = crate::app::jobs::stop_stale_workers(home);
    let sessions = list(home)?;
    let envs = crate::envs::live_instances(home)?;
    let pid_alive = |labels: &str| {
        docker::label_value(labels, LABEL_PID).and_then(|p| p.parse::<i32>().ok()).is_some_and(|pid| {
            pid != std::process::id() as i32
                && Command::new("kill").args(["-0", &pid.to_string()]).status().is_ok_and(|s| s.success())
        })
    };
    // Environment resources recorded by a live `geo env up` session are owned;
    // everything else is judged by whether its creating process is alive.
    let env_owned = |labels: &str| {
        docker::label_value(labels, crate::docker::LABEL_OWNER)
            .and_then(|o| o.strip_prefix(&format!("{}/", crate::envs::SESSION_OWNER)).map(String::from))
            .is_some_and(|inst| envs.contains(&inst))
    };
    for (cid, labels) in docker::owned_containers(&home.host_id)? {
        let kind = docker::label_value(&labels, LABEL_KIND).unwrap_or_default();
        let keep = match kind.as_str() {
            "shell" => {
                let name = docker::run(&["inspect", "-f", "{{.Name}}", &cid]).unwrap_or_default();
                let name = name.trim().trim_start_matches('/');
                sessions.iter().any(|s| s.container == name && s.state == "active")
            }
            _ => env_owned(&labels) || pid_alive(&labels),
        };
        if !keep {
            docker::run(&["rm", "-f", "-v", &cid]).ok();
            removed.push(cid);
        }
    }
    let filter = format!("label={LABEL_HOST}={}", home.host_id);
    for (what, list_args, rm_args) in [
        (
            "network",
            vec!["network", "ls", "--filter", filter.as_str(), "--format", "{{.ID}}\t{{.Labels}}"],
            vec!["network", "rm"],
        ),
        ("image", vec!["images", "--filter", filter.as_str(), "--format", "{{.ID}}"], vec!["rmi", "-f"]),
    ] {
        let out = docker::run(&list_args).unwrap_or_default();
        for line in out.lines() {
            let (id, labels) = match line.split_once('\t') {
                Some((i, l)) => (i.to_string(), l.to_string()),
                // Images: labels via inspect, rendered as k=v,k=v like other listings.
                None => {
                    let l = docker::run(&[
                        "image",
                        "inspect",
                        "-f",
                        "{{range $k, $v := .Config.Labels}}{{$k}}={{$v}},{{end}}",
                        line.trim(),
                    ])
                    .unwrap_or_default();
                    (line.trim().to_string(), l.trim().trim_end_matches(',').to_string())
                }
            };
            let (id, labels) = (id.as_str(), labels.as_str());
            if env_owned(labels) || pid_alive(labels) {
                continue;
            }
            let mut a = rm_args.clone();
            a.push(id);
            if docker::run(&a).is_ok() {
                removed.push(format!("{what}:{id}"));
            }
        }
    }
    // Images Geometer pulled that no container uses any more.
    // Images pulled by environments that a live record owns are theirs to remove.
    let owned: Vec<String> =
        crate::envs::list(home).map(|v| v.into_iter().flat_map(|e| e.state.pulled).collect()).unwrap_or_default();
    let ledger = home.pull_ledger();
    let candidates: Vec<String> =
        geo_env::images::ledger_entries(&ledger).into_iter().filter(|i| !owned.contains(i)).collect();
    let (gone, _) = geo_env::images::remove_pulled(&candidates, Some(&ledger));
    removed.extend(gone.into_iter().map(|i| format!("pulled-image:{i}")));
    Ok(removed)
}
