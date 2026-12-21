//! Promote an interactive terminal session to a workload (Q41, plan R5).
//!
//! A session is discovery evidence; promotion is a separate, explicit step
//! that turns what was typed into an ActionGraph and refuses what it cannot
//! stand behind:
//! - the commands come from the session's explicit record (exit status and
//!   working directory per command), never from the PTY transcript;
//! - the sandbox's workspace, edits included, is frozen as the workload's
//!   revision (an artifact), so replay runs on what the session ran on;
//! - external inputs are parameterized: URLs become slots with their
//!   captured default; credentials are replaced by secret references and are
//!   never stored (a gap: the replay needs them supplied);
//! - manual inputs Geometer did not capture (a browser, an interactive
//!   `read`, anything declared with --manual) are gaps, and a recipe with
//!   such a gap cannot claim replay.
//!
//! Replay runs the commands in fresh sandboxes built from the frozen
//! workspace (a clean reset each time) and compares every command's exit
//! status with the recorded one.

use crate::docker;
use crate::home::Home;
use crate::sandbox::{CreateSpec, Limits, Sandbox, WORKSPACE};
use crate::session;
use anyhow::{Context, Result, bail};
use geo_contracts::*;
use geo_workloads::{fact, gap, new_node};
use serde_json::{Value as J, json};
use std::collections::BTreeMap;
use std::sync::atomic::AtomicBool;
use std::time::Duration;

pub const NS: &str = "workloads-promoted";

/// One recorded command.
#[derive(Debug, Clone, PartialEq)]
pub struct Recorded {
    pub status: i64,
    /// Working directory before the command ran.
    pub cwd: String,
    pub command: String,
}

/// Parse /geo/session/commands: `<status>\t<cwd after>\t  <n>  <command>`.
/// An empty line at the prompt repeats the previous history number; it is
/// not a new command.
pub fn parse_record(text: &str) -> Vec<Recorded> {
    let mut out: Vec<Recorded> = vec![];
    let mut last_n = None;
    let mut cwd = WORKSPACE.to_string();
    for l in text.lines() {
        let mut f = l.splitn(3, '\t');
        let (Some(s), Some(after), Some(h)) = (f.next(), f.next(), f.next()) else { continue };
        let h = h.trim_start();
        let Some((n, cmd)) = h.split_once(char::is_whitespace) else { continue };
        let cmd = cmd.trim();
        if last_n == Some(n.to_string()) || cmd.is_empty() {
            cwd = after.to_string();
            continue;
        }
        last_n = Some(n.to_string());
        out.push(Recorded { status: s.parse().unwrap_or(-1), cwd: cwd.clone(), command: cmd.to_string() });
        cwd = after.to_string();
    }
    out
}

/// Commands that need a person or a browser Geometer does not capture.
const MANUAL: &[&str] =
    &["xdg-open ", "open http", "sensible-browser", "python -m webbrowser", "python3 -m webbrowser", "w3m ", "lynx "];

fn is_manual(cmd: &str) -> bool {
    MANUAL.iter().any(|m| cmd.contains(m)) || cmd.split([';', '&', '|']).any(|c| c.trim_start().starts_with("read "))
}

/// Tokens that are credentials: a KEY=value with a secret-like key, or a
/// value that looks like a credential.
pub(crate) fn secret_tokens(cmd: &str) -> Vec<String> {
    let mut out = vec![];
    for t in cmd.split_whitespace() {
        let t = t.trim_matches(|c| c == '"' || c == '\'');
        if let Some((k, v)) = t.split_once('=')
            && geo_contracts::redact::is_secret_key(k)
            && v.len() >= 4
        {
            out.push(v.trim_matches(|c| c == '"' || c == '\'').to_string());
        } else if geo_contracts::redact::looks_like_credential(t) {
            out.push(t.to_string());
        } else if let Some(v) = t.strip_prefix("Bearer:").or_else(|| t.strip_prefix("token=")) {
            out.push(v.to_string());
        }
    }
    out
}

pub struct Promoted {
    pub recipe: WorkloadRecipe,
    pub commands: usize,
    pub edited: bool,
}

/// Build the recipe from a live session.
pub fn promote(home: &Home, id: &str, manual: &[String]) -> Result<Promoted> {
    let s = session::get(home, id)?;
    if !session::is_running(&s) {
        bail!("session {id} is not running: promote it before stopping it");
    }
    let record = docker::docker()
        .args(["exec", &s.container, "cat", session::COMMANDS])
        .output()
        .ok()
        .filter(|o| o.status.success())
        .map(|o| String::from_utf8_lossy(&o.stdout).into_owned());
    let mut gaps: Vec<Gap> = vec![];
    let mut facts = vec![];
    let commands = match &record {
        Some(t) => parse_record(t),
        None => {
            gaps.push(gap(
                gaps.len() + 1,
                Capability::Reproduce,
                format!("session {id}"),
                "no commands were recorded (the session's shell is not bash, which records them): nothing to replay",
                true,
            ));
            vec![]
        }
    };
    // The workspace, edits included, frozen as this workload's revision.
    let now = session::workspace_digest(&s)?;
    let edited = now != s.start_workspace;
    let skip: Vec<String> = geo_discover::SKIP_DIRS.iter().map(|d| format!("--exclude=./{d}")).collect();
    let tar = docker::docker()
        .args(["exec", &s.container, "sh", "-c", &format!("cd {WORKSPACE} && tar -cf - {} .", skip.join(" "))])
        .output()?;
    if !tar.status.success() {
        bail!("capturing the session workspace failed: {}", String::from_utf8_lossy(&tar.stderr).trim());
    }
    let snapshot = home.store.publish(&tar.stdout, "session_workspace")?;
    if edited {
        facts.push(fact(
            "revision",
            format!("the session edited the source: new revision {now} (it started from {})", s.start_workspace),
            WORKSPACE,
            None,
            Confidence::Certain,
        ));
    }
    let actor = geo_workloads::actor("session", None);
    let mut nodes = vec![];
    let mut params = BTreeMap::new();
    let mut slots = vec![];
    let mut urls = 0;
    let mut secrets = 0;
    let url = regex_lite_urls;
    for (i, c) in commands.iter().enumerate() {
        let mut cmd = c.command.clone();
        for t in secret_tokens(&cmd) {
            secrets += 1;
            let sid = Id::new(format!("session-secret-{secrets}"))?;
            cmd = cmd.replace(&t, &geo_contracts::redact::placeholder(&sid));
            gaps.push(gap(
                gaps.len() + 1,
                Capability::Reproduce,
                format!("command {}", i + 1),
                format!(
                    "the command used a credential; it is not stored ({}); a replay needs it supplied",
                    geo_contracts::redact::placeholder(&sid)
                ),
                true,
            ));
        }
        let mut n = new_node(&format!("c{}", i + 1), "session", Boundary::Process, &format!("session:{cmd}"));
        for u in url(&cmd) {
            urls += 1;
            let slot = format!("url-{urls}");
            cmd = cmd.replace(&u, &format!("{{{{{slot}}}}}"));
            slots.push(geo_workloads::slot(&slot, "url"));
            params.insert(slot.clone(), Value::str(&u));
            n.inputs.insert(format!("vars.{slot}"), Binding::Slot { slot: Id::new(slot)? });
        }
        n.op.name = format!("session:{cmd}");
        n.source = Some(WorkloadSource::Session);
        n.expect = Some(Expectation::Unknown);
        n.inputs.insert("command".into(), Binding::Literal { value: Value::str(&cmd) });
        n.inputs.insert("cwd".into(), Binding::Literal { value: Value::str(&c.cwd) });
        n.inputs.insert("expect.exit".into(), Binding::Literal { value: Value::int(c.status as i128) });
        if i > 0 {
            n.after = vec![nodes.last().map(|x: &ActionNode| x.id.clone()).unwrap()];
        }
        if is_manual(&c.command) {
            gaps.push(gap(
                gaps.len() + 1,
                Capability::Reproduce,
                format!("command {}: {}", i + 1, c.command.chars().take(80).collect::<String>()),
                "relies on manual input (a browser or an interactive prompt) that was not captured",
                true,
            ));
        }
        nodes.push(n);
    }
    for m in manual {
        gaps.push(gap(
            gaps.len() + 1,
            Capability::Reproduce,
            format!("session {id}"),
            format!("declared manual input: {m}"),
            true,
        ));
    }
    let rid = format!("session.{id}");
    let graph = ActionGraph { id: Id::new(&rid)?, actors: vec![actor], slots, nodes };
    let mut recipe = geo_workloads::recipe(&rid, graph, vec![WorkloadSource::Session], facts, params, gaps);
    let mut config = BTreeMap::new();
    config.insert("image".to_string(), s.record.image.clone());
    if let Some(d) = &s.record.image_digest {
        config.insert("image_digest".to_string(), d.clone());
    }
    config.insert("network".to_string(), s.record.network.as_str().to_string());
    config.insert("workspace_artifact".to_string(), snapshot.to_string());
    config.insert("started_from".to_string(), s.start_workspace.clone());
    recipe.pins =
        Some(WorkloadPins { revision: Digest::parse(&now).context("workspace digest")?, environment: None, config });
    if commands.is_empty() {
        recipe.replayable = false;
    }
    home.store.put_kv(NS, &rid, &recipe.encode())?;
    home.store.event(None, "session_promoted", &format!("{id} -> {rid} ({} commands)", commands.len()))?;
    Ok(Promoted { commands: commands.len(), recipe, edited })
}

/// http(s) URLs in a command (external inputs).
fn regex_lite_urls(cmd: &str) -> Vec<String> {
    cmd.split(|c: char| c.is_whitespace() || c == '"' || c == '\'')
        .filter(|t| t.starts_with("http://") || t.starts_with("https://"))
        .map(str::to_string)
        .collect()
}

pub fn load(home: &Home, recipe: &str) -> Result<WorkloadRecipe> {
    Ok(WorkloadRecipe::decode(
        &home.store.get_kv(NS, recipe)?.with_context(|| format!("no promoted workload {recipe}"))?,
    )?)
}

fn shell_quote(s: &str) -> String {
    format!("'{}'", s.replace('\'', "'\\''"))
}

/// The replay script: each command in its recorded directory, its exit
/// status printed after it.
fn script(r: &WorkloadRecipe) -> Result<String> {
    let mut out = String::from("cd /workspace\n");
    for (i, n) in r.graph.nodes.iter().enumerate() {
        let lit = |k: &str| match n.inputs.get(k) {
            Some(Binding::Literal { value: Value::Str(s) }) => Some(s.clone()),
            _ => None,
        };
        let mut cmd = lit("command").context("command")?;
        for (k, b) in &n.inputs {
            if let (Some(v), Binding::Slot { slot }) = (k.strip_prefix("vars."), b) {
                let Some(Value::Str(val)) = r.parameters.get(slot.as_str()) else { bail!("slot {slot} has no value") };
                cmd = cmd.replace(&format!("{{{{{v}}}}}"), val);
            }
        }
        let cwd = lit("cwd").unwrap_or_else(|| "/workspace".into());
        out.push_str(&format!("cd {} 2>/dev/null\n{cmd}\necho \"__geo_exit {} $?\"\n", shell_quote(&cwd), i + 1));
    }
    Ok(out)
}

/// Replay a promoted session `times` times, each in a fresh sandbox built
/// from the frozen workspace.
pub fn replay(home: &Home, recipe: &str, times: usize) -> Result<J> {
    let r = load(home, recipe)?;
    if !r.replayable {
        return Ok(json!({
            "recipe": recipe, "reproduction": ReproductionState::NotAttempted.as_str(),
            "refused": "the recipe is incomplete and cannot claim replay",
            "gaps": r.gaps.iter().map(|g| json!({"subject": g.subject, "reason": g.reason})).collect::<Vec<_>>(),
        }));
    }
    let pins = r.pins.clone().context("promoted workload without pins")?;
    let image = pins.config.get("image").context("pinned image")?.clone();
    let artifact = Digest::parse(pins.config.get("workspace_artifact").context("workspace artifact")?)
        .context("artifact digest")?;
    let tar = home.store.read(&artifact)?;
    let expected: Vec<i64> = r
        .graph
        .nodes
        .iter()
        .map(|n| match n.inputs.get("expect.exit") {
            Some(Binding::Literal { value }) => value.as_i128().unwrap_or(-1) as i64,
            _ => -1,
        })
        .collect();
    let body = script(&r)?;
    let mut runs = vec![];
    for k in 1..=times.max(1) {
        let dir = crate::sandbox::tempfile_path("geo-replay-ws");
        std::fs::create_dir_all(&dir)?;
        let untar = std::process::Command::new("tar")
            .args(["-xf", "-", "-C"])
            .arg(&dir)
            .stdin(std::process::Stdio::piped())
            .spawn()
            .and_then(|mut c| {
                use std::io::Write;
                c.stdin.take().unwrap().write_all(&tar)?;
                c.wait()
            })?;
        if !untar.success() {
            bail!("restoring the frozen workspace failed");
        }
        let files: Vec<std::path::PathBuf> = walk(&dir);
        let revision = ProjectRevision { digest: pins.revision.clone(), vcs: None, inputs: vec![] };
        let result = (|| -> Result<J> {
            let mut sb = Sandbox::create(CreateSpec {
                host_id: &home.host_id,
                kind: "replay",
                owner: "workload-replay",
                image: &image,
                network: if pins.config.get("network").map(String::as_str) == Some("none") {
                    NetworkPolicy::None
                } else {
                    NetworkPolicy::Open
                },
                mode: SessionMode::Campaign,
                limits: Limits::default(),
                root: &dir,
                files: &files,
                revision,
                main: vec!["sh".into(), "-c".into(), "while :; do sleep 3600; done".into()],
                tty: false,
                pull_ledger: Some(&home.pull_ledger()),
            })?;
            let shell = if sb
                .exec(
                    &["sh".into(), "-c".into(), "command -v bash".into()],
                    ".",
                    &[],
                    Duration::from_secs(20),
                    &AtomicBool::new(false),
                )?
                .exit_code
                == Some(0)
            {
                "bash"
            } else {
                "sh"
            };
            let e = sb.exec(
                &[shell.into(), "-c".into(), body.clone()],
                ".",
                &[],
                Duration::from_secs(900),
                &AtomicBool::new(false),
            )?;
            sb.remove();
            let out = String::from_utf8_lossy(&e.stdout).into_owned();
            let got: BTreeMap<usize, i64> = out
                .lines()
                .filter_map(|l| {
                    let mut p = l.strip_prefix("__geo_exit ")?.split(' ');
                    Some((p.next()?.parse().ok()?, p.next()?.parse().ok()?))
                })
                .collect();
            let statuses: Vec<Option<i64>> = (1..=expected.len()).map(|i| got.get(&i).copied()).collect();
            let matches = statuses.iter().zip(&expected).all(|(g, e)| g == &Some(*e));
            Ok(json!({"run": k, "statuses": statuses, "matches": matches, "timed_out": e.timed_out}))
        })();
        let _ = std::fs::remove_dir_all(&dir);
        runs.push(result?);
    }
    let all = runs.iter().all(|r| r["matches"] == true);
    let out = json!({
        "recipe": recipe,
        "revision": pins.revision.as_str(),
        "commands": r.graph.nodes.iter().map(|n| n.op.name.trim_start_matches("session:").to_string()).collect::<Vec<_>>(),
        "expected": expected,
        "runs": runs,
        "reproduction": if all { ReproductionState::WorkloadRepeated.as_str() } else { ReproductionState::Diverged.as_str() },
        "criterion": "every command exits as recorded, in each fresh sandbox built from the frozen workspace",
    });
    home.store.put_kv(
        "replays",
        &format!("{recipe}-{}", home.store.list_kv("replays")?.len()),
        &serde_json::to_vec(&out)?,
    )?;
    Ok(out)
}

fn walk(dir: &std::path::Path) -> Vec<std::path::PathBuf> {
    let mut out = vec![];
    let mut stack = vec![dir.to_path_buf()];
    while let Some(d) = stack.pop() {
        for e in std::fs::read_dir(&d).into_iter().flatten().flatten() {
            let p = e.path();
            if p.is_dir() {
                stack.push(p);
            } else if let Ok(rel) = p.strip_prefix(dir) {
                out.push(rel.to_path_buf());
            }
        }
    }
    out.sort();
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn records_parse_with_cwd_and_repeats_skipped() {
        let t = "0\t/workspace\t    1  ls\n0\t/workspace\t    1  ls\n0\t/workspace/calc\t    2  cd calc\n1\t/workspace/calc\t    3  python -c 'import sys; sys.exit(1)'\n";
        let r = parse_record(t);
        assert_eq!(r.len(), 3);
        assert_eq!(r[1], Recorded { status: 0, cwd: "/workspace".into(), command: "cd calc".into() });
        assert_eq!(r[2].cwd, "/workspace/calc");
        assert_eq!(r[2].status, 1);
    }

    #[test]
    fn manual_inputs_and_credentials_are_detected() {
        assert!(is_manual("xdg-open http://localhost:3000"));
        assert!(is_manual("read -p 'code: ' c; echo $c"));
        assert!(!is_manual("python -m pytest"));
        assert_eq!(secret_tokens("API_TOKEN=abcd1234 curl http://x"), ["abcd1234"]);
        assert!(secret_tokens("echo hello").is_empty());
        assert_eq!(
            regex_lite_urls("curl -s https://example.org/a 'http://x:8/b'"),
            ["https://example.org/a", "http://x:8/b"]
        );
    }
}
