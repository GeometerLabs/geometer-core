//! In-place reset of application containers (Explanation 27).
//!
//! An application service that only hosts actors (the container's own
//! process is a keepalive such as `sleep infinity`, the agent runs through
//! `docker exec`) does not need a new container per trial. The reset instead:
//! kills every process that is not part of the container's start-up
//! baseline, then *verifies* what recreation used to assume: the process
//! set equals the baseline (keepalive only), the container filesystem equals
//! its image (`docker diff` is empty), no anonymous volume or mount holds
//! state, and `/dev/shm` is empty. Any check that cannot be made, or fails,
//! falls back to recreating the container, and the receipt says which.
//!
//! What is not observed: the keepalive process's own memory (it runs no
//! agent code) and kernel state outside those checks (for example
//! conntrack entries of killed connections).

use crate::runtime::{Env, dk, legacy_timers};
use anyhow::{Result, anyhow};
use geo_contracts::ServiceKind;
use std::collections::{BTreeMap, BTreeSet};
use std::process::{Command, Stdio};

/// Baseline of one application container at start.
#[derive(Debug, Clone)]
pub enum AppBaseline {
    /// Processes present after start (pid, arguments), all keepalives; and
    /// what the host itself wrote into the container at start (the test CA,
    /// declared file copies): its `docker diff` lines and each non-directory
    /// entry's checksum, which a reset must find unchanged.
    Eligible { procs: BTreeSet<(u32, String)>, diff: BTreeSet<String>, sums: BTreeMap<String, String> },
    /// Why the container is always recreated.
    Recreate(String),
}

/// Lists `pid state args` of every process but this shell; with arguments,
/// first kills every process that is not one of them (and not zombie).
const SNAPSHOT: &str = r#"
me=$$
keep=" $* "
if [ $# -gt 0 ]; then
  for d in /proc/[0-9]*; do
    p=${d#/proc/}
    [ "$p" = "$me" ] && continue
    case "$keep" in *" $p "*) continue;; esac
    st=
    while read -r k v; do [ "$k" = State: ] && { st=${v%% *}; break; }; done 2>/dev/null < $d/status
    [ "$st" = Z ] && continue
    kill -9 "$p" 2>/dev/null
  done
  n=0
  while [ $n -lt 40 ]; do
    left=0
    for d in /proc/[0-9]*; do
      p=${d#/proc/}
      [ "$p" = "$me" ] && continue
      case "$keep" in *" $p "*) continue;; esac
      st=
      while read -r k v; do [ "$k" = State: ] && { st=${v%% *}; break; }; done 2>/dev/null < $d/status
      [ "$st" = Z ] && continue
      [ -e "$d" ] && left=1
    done
    [ $left = 0 ] && break
    n=$((n+1))
    sleep 0.05 2>/dev/null || sleep 1
  done
fi
for d in /proc/[0-9]*; do
  p=${d#/proc/}
  [ "$p" = "$me" ] && continue
  st=
  while read -r k v; do [ "$k" = State: ] && { st=${v%% *}; break; }; done 2>/dev/null < $d/status
  [ "$st" = Z ] && continue
  [ -e "$d" ] || continue
  a=$(tr '\0' ' ' < $d/cmdline 2>/dev/null)
  echo "P $p $a"
done
set -- /dev/shm/*
[ -e "$1" ] && echo "SHM nonempty"
true
"#;

/// A keepalive: the container's process only waits; it runs no agent code.
/// Recognised by its whole command line: `sleep infinity`, `tail -f /dev/null`,
/// `true`, or a shell that only traps signals, sleeps and waits. Anything
/// else (a loop, an interpreter, a server) is code whose memory would carry
/// over, so its container is recreated.
fn keepalive(args: &str) -> bool {
    let cleaned: String = args.chars().map(|c| if "'\";&()".contains(c) { ' ' } else { c }).collect();
    let toks: Vec<&str> = cleaned.split_whitespace().collect();
    const OK: &[&str] = &[
        "sh",
        "bash",
        "dash",
        "ash",
        "/bin/sh",
        "/bin/bash",
        "-c",
        "trap",
        "exit",
        "0",
        "TERM",
        "INT",
        "sleep",
        "infinity",
        "wait",
        "tail",
        "-f",
        "/dev/null",
        "true",
        "/usr/bin/sleep",
        "/bin/sleep",
        "/usr/bin/tail",
        "/usr/bin/true",
        "tini",
        "--",
        "/sbin/tini",
        "/usr/bin/tini",
        "docker-init",
    ];
    let waits = toks.iter().any(|t| {
        matches!(
            *t,
            "sleep" | "tail" | "wait" | "true" | "/usr/bin/sleep" | "/bin/sleep" | "/usr/bin/tail" | "/usr/bin/true"
        )
    });
    (toks.is_empty() || waits) && toks.iter().all(|t| OK.contains(t) || t.chars().all(|c| c.is_ascii_digit()))
}

fn parse(out: &str) -> (BTreeSet<(u32, String)>, bool) {
    let mut procs = BTreeSet::new();
    let mut shm = false;
    for l in out.lines() {
        if let Some(rest) = l.strip_prefix("P ") {
            let (pid, args) = rest.split_once(' ').unwrap_or((rest, ""));
            if let Ok(p) = pid.parse() {
                procs.insert((p, args.trim().to_string()));
            }
        } else if l.starts_with("SHM") {
            shm = true;
        }
    }
    (procs, shm)
}

fn run_snapshot(container: &str, keep: &[u32]) -> Result<(BTreeSet<(u32, String)>, bool)> {
    let mut c = Command::new(std::env::var("GEO_DOCKER").unwrap_or_else(|_| "docker".into()));
    c.args(["exec", container, "sh", "-c", SNAPSHOT, "sh"]);
    for p in keep {
        c.arg(p.to_string());
    }
    let out = c.stdin(Stdio::null()).output()?;
    if !out.status.success() {
        return Err(anyhow!("process listing failed: {}", String::from_utf8_lossy(&out.stderr).trim()));
    }
    Ok(parse(&String::from_utf8_lossy(&out.stdout)))
}

impl Env {
    /// Record how an application container may be reset (after it started).
    pub fn capture_app_baseline(&mut self, id: &str) {
        self.keepalive_apps.remove(id);
        let (b, keepalive) = self
            .app_baseline_of(id)
            .unwrap_or_else(|e| (AppBaseline::Recreate(format!("baseline not captured: {e:#}")), false));
        if keepalive {
            self.keepalive_apps.insert(id.to_string());
        }
        self.app_baselines.insert(id.to_string(), b);
    }

    /// The baseline, and whether the container's own process is a keepalive
    /// (SIGTERM would only wait out the stop timeout: it may be removed at once).
    fn app_baseline_of(&self, id: &str) -> Result<(AppBaseline, bool)> {
        let s = self.service(id).ok_or_else(|| anyhow!("no service {id}"))?;
        if s.kind != ServiceKind::Application {
            return Ok((AppBaseline::Recreate("not an application".into()), false));
        }
        let c = self.container(id).ok_or_else(|| anyhow!("{id} is not running"))?.to_string();
        let (procs, _) = run_snapshot(&c, &[])?;
        if procs.is_empty() {
            return Ok((AppBaseline::Recreate("no process listing".into()), false));
        }
        if let Some((_, a)) = procs.iter().find(|(_, a)| !keepalive(a)) {
            return Ok((
                AppBaseline::Recreate(format!(
                    "the container's own process is not a keepalive ({}): its memory would carry over",
                    a.chars().take(60).collect::<String>()
                )),
                false,
            ));
        }
        let mounts = dk(&["inspect", "-f", "{{len .Mounts}}", &c])?;
        if mounts.trim() != "0" {
            return Ok((
                AppBaseline::Recreate(format!("{} volume(s) or mount(s) outside the image", mounts.trim())),
                true,
            ));
        }
        // What the host wrote at start (test CA, declared copies) is the
        // baseline; a reset must find it byte for byte.
        let diff: BTreeSet<String> = dk(&["diff", &c])?.lines().map(str::to_string).collect();
        if diff.iter().any(|l| !l.starts_with("A ") && !l.starts_with("C ")) {
            return Ok((AppBaseline::Recreate("the image's files are deleted at start".into()), true));
        }
        let sums = sums_of(&c, &diff).map_err(|e| anyhow!(e))?;
        Ok((AppBaseline::Eligible { procs, diff, sums }, true))
    }

    /// Fence an application in place, first half: kill every process outside
    /// the baseline and check that only the baseline processes remain and
    /// `/dev/shm` is empty (about 40 ms). Ok(check) is the second half, the
    /// filesystem verification (`docker diff` takes ~0.6 s on a large image),
    /// which may run beside the rest of the reset because nothing is running
    /// in the container any more. Err(reason) means recreate it.
    pub(crate) fn fence_in_place(&self, id: &str) -> Result<FsCheck, String> {
        if legacy_timers() {
            return Err("GEO_PERF_LEGACY: recreated".into());
        }
        let Some(AppBaseline::Eligible { procs: base, diff, sums }) = self.app_baselines.get(id) else {
            return Err(match self.app_baselines.get(id) {
                Some(AppBaseline::Recreate(why)) => why.clone(),
                _ => "no baseline".into(),
            });
        };
        let c = self.container(id).ok_or("container not running")?.to_string();
        let keep: Vec<u32> = base.iter().map(|(p, _)| *p).collect();
        let t0 = std::time::Instant::now();
        let (now, shm) = run_snapshot(&c, &keep).map_err(|e| format!("{e:#}"))?;
        if &now != base {
            let extra: Vec<String> = now.difference(base).map(|(p, a)| format!("{p}: {a}")).take(3).collect();
            let gone: Vec<String> = base.difference(&now).map(|(p, a)| format!("{p}: {a}")).take(3).collect();
            return Err(format!("process set differs from the baseline (extra {extra:?}, missing {gone:?})"));
        }
        if shm {
            return Err("/dev/shm is not empty".into());
        }
        Ok(FsCheck {
            container: c,
            base_diff: diff.clone(),
            base_sums: sums.clone(),
            kill_ms: t0.elapsed().as_millis(),
        })
    }
}

/// The filesystem half of an in-place reset: the container's `docker diff`
/// must equal the start-up baseline once what the agent added is removed.
pub struct FsCheck {
    container: String,
    base_diff: BTreeSet<String>,
    base_sums: BTreeMap<String, String>,
    kill_ms: u128,
}

impl FsCheck {
    /// Ok(note) when the filesystem is proven equal to a fresh container's
    /// for everything checked; Err(reason) when it cannot be restored in place.
    pub fn run(self) -> Result<String, String> {
        let c = &self.container;
        let t1 = std::time::Instant::now();
        let diff: BTreeSet<String> =
            dk(&["diff", c]).map_err(|e| format!("{e:#}"))?.lines().map(str::to_string).collect();
        let diff_ms = t1.elapsed().as_millis();
        let t2 = std::time::Instant::now();
        let mut removed = 0;
        if diff != self.base_diff {
            removed = clean_added(c, &diff, &self.base_diff)?;
        }
        let clean_ms = t2.elapsed().as_millis();
        let t3 = std::time::Instant::now();
        if !self.base_sums.is_empty() {
            let now = sums_of(c, &self.base_diff)?;
            if now != self.base_sums {
                let bad: Vec<&String> =
                    self.base_sums.iter().filter(|(k, v)| now.get(*k) != Some(*v)).map(|(k, _)| k).take(3).collect();
                return Err(format!("a file the host wrote at start changed ({bad:?})"));
            }
        }
        let timing = format!(
            "kill and process check {} ms, docker diff {diff_ms} ms, cleaning {clean_ms} ms, baseline checksums {} ms",
            self.kill_ms,
            t3.elapsed().as_millis()
        );
        Ok(if removed > 0 {
            format!(
                "{removed} path(s) the agent added over the image removed, then docker diff equals the start-up baseline ({timing})"
            )
        } else {
            format!("docker diff equals the start-up baseline ({timing})")
        })
    }
}

/// The agent left files behind (a log, a cache, `/data`): paths the container
/// *added* over its image are removed, which restores the image's content
/// exactly. Anything else (a changed or deleted file of the image) cannot be
/// restored in place and means recreation. What may remain is a changed
/// directory whose own entries are all the image's (its mtime or mode
/// differs); that is stated in Explanation 27, not proven away. One `docker
/// diff` is enough: the removal is checked path by path in the container.
fn clean_added(c: &str, diff: &BTreeSet<String>, base: &BTreeSet<String>) -> Result<usize, String> {
    let mut adds: Vec<String> = vec![];
    let mut dirs: Vec<String> = vec![];
    for l in diff.difference(base) {
        let (kind, path) = l.split_once(' ').ok_or_else(|| format!("unreadable docker diff line {l:?}"))?;
        match kind {
            "A" => {
                let bad = !path.starts_with('/')
                    || path == "/"
                    || ["/proc", "/sys", "/dev"].iter().any(|p| path == *p || path.starts_with(&format!("{p}/")));
                if bad {
                    return Err(format!("added path {path:?} is not removed in place"));
                }
                adds.push(path.to_string());
            }
            "C" => dirs.push(path.to_string()),
            _ => return Err(format!("container filesystem differs from its image ({l})")),
        }
    }
    if let Some(gone) = base.difference(diff).next() {
        return Err(format!("a start-up path is gone ({gone})"));
    }
    // Children of an added directory go with it.
    adds.sort();
    let mut top: Vec<String> = vec![];
    for a in adds {
        if !top.last().is_some_and(|t| a.starts_with(&format!("{t}/"))) {
            top.push(a);
        }
    }
    if top.len() > 500 {
        return Err(format!("{} added paths: recreated instead of cleaned", top.len()));
    }
    // Removed and checked gone; changed paths must be directories. One exec.
    let script = "mode=rm; for p; do \
        if [ \"$p\" = -- ]; then mode=dir; continue; fi; \
        if [ $mode = rm ]; then rm -rf -- \"$p\"; if [ -e \"$p\" ] || [ -L \"$p\" ]; then echo \"$p\"; exit 3; fi; \
        else if [ ! -d \"$p\" ] || [ -L \"$p\" ]; then echo \"$p\"; exit 4; fi; fi; done";
    let mut cmd = Command::new(std::env::var("GEO_DOCKER").unwrap_or_else(|_| "docker".into()));
    cmd.args(["exec", c, "sh", "-c", script, "sh"]).args(&top).arg("--").args(&dirs);
    let out = cmd.stdin(Stdio::null()).output().map_err(|e| format!("{e:#}"))?;
    match out.status.code() {
        Some(0) => Ok(top.len()),
        Some(3) => Err(format!("an added path could not be removed ({})", String::from_utf8_lossy(&out.stdout).trim())),
        Some(4) => Err(format!("a changed path is not a directory ({})", String::from_utf8_lossy(&out.stdout).trim())),
        _ => Err(format!("cleaning failed: {}", String::from_utf8_lossy(&out.stderr).trim())),
    }
}

/// Checksums of the non-directory entries of a `docker diff` listing.
fn sums_of(c: &str, diff: &BTreeSet<String>) -> Result<BTreeMap<String, String>, String> {
    let paths: Vec<&str> = diff.iter().filter_map(|l| l.split_once(' ').map(|x| x.1)).collect();
    if paths.is_empty() {
        return Ok(BTreeMap::new());
    }
    let script = "for p; do if [ -d \"$p\" ] && [ ! -L \"$p\" ]; then continue; fi; \
        printf '%s\\t%s\\n' \"$p\" \"$(cksum < \"$p\" 2>/dev/null || echo unreadable)\"; done";
    let mut cmd = Command::new(std::env::var("GEO_DOCKER").unwrap_or_else(|_| "docker".into()));
    cmd.args(["exec", c, "sh", "-c", script, "sh"]).args(&paths);
    let out = cmd.stdin(Stdio::null()).output().map_err(|e| format!("{e:#}"))?;
    if !out.status.success() {
        return Err(format!("checksums failed: {}", String::from_utf8_lossy(&out.stderr).trim()));
    }
    Ok(String::from_utf8_lossy(&out.stdout)
        .lines()
        .filter_map(|l| l.split_once('\t').map(|(p, s)| (p.to_string(), s.to_string())))
        .collect())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn keepalives_are_recognised_and_code_is_not() {
        for ok in [
            "sleep infinity",
            "sleep 3600",
            "tail -f /dev/null",
            "sh -c trap 'exit 0' TERM; sleep infinity & wait",
            "/bin/sh -c trap 'exit 0' TERM; sleep infinity & wait",
            "true",
            "",
        ] {
            assert!(keepalive(ok), "{ok:?} is a keepalive");
        }
        for not in [
            "node server.js",
            "python /app/src/main.py",
            "sh -c while true; do sleep 1; done",
            "sh -c sleep infinity; node worker.js",
            "sleep infinity node",
            "sh -c exit 0",
            "tail -f /var/log/app.log",
        ] {
            assert!(!keepalive(not), "{not:?} runs code");
        }
    }

    #[test]
    fn snapshot_output_is_parsed() {
        let (p, shm) = parse("P 1 sleep infinity \nP 7 sh -c x\nSHM nonempty\nnoise\n");
        assert!(shm);
        assert_eq!(p.len(), 2);
        assert!(p.contains(&(1, "sleep infinity".to_string())));
    }
}
