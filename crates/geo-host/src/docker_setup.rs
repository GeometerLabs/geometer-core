//! Getting a container runtime ready, for people who have never used one: say in plain words whether
//! Docker is ready, stopped or missing, and offer the one action that fixes it (ADR-0035).
//!
//! - Docker Desktop installed but stopped: start it (`open -a Docker`).
//! - Colima installed but stopped: start it (`colima start`).
//! - Nothing installed, macOS with Homebrew: install Colima and the Docker command line with Homebrew
//!   (open source, no licence terms), then start Colima.
//! - Anything else (no Homebrew, Linux): instructions only. Geometer never runs `sudo`.
//!
//! Nothing runs until the person confirms the action shown with its exact commands; the action then
//! runs in the background with plain phases and its output kept, like the local model setup.

use crate::docker;
use serde_json::{Value as J, json};
use std::io::{BufRead, BufReader};
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::Mutex;
use std::time::{Duration, Instant};

/// What can be found out about this computer without changing anything.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Facts {
    pub macos: bool,
    /// `docker version` answered: the runtime is ready.
    pub ready: bool,
    pub version: Option<String>,
    /// Why it is not ready, in the words `docker::preflight` uses.
    pub problem: Option<String>,
    pub docker_cli: Option<PathBuf>,
    pub desktop_app: bool,
    pub colima: Option<PathBuf>,
    pub brew: Option<PathBuf>,
}

/// The one thing Geometer offers to do.
#[derive(Clone, Debug, PartialEq)]
pub enum Plan {
    Ready,
    StartDesktop,
    StartColima {
        colima: PathBuf,
    },
    InstallColima {
        brew: PathBuf,
    },
    /// Nothing Geometer can do by itself: plain instructions.
    Instructions,
}

impl Plan {
    pub fn action(&self) -> &'static str {
        match self {
            Plan::Ready => "none",
            Plan::StartDesktop => "start_desktop",
            Plan::StartColima { .. } => "start_colima",
            Plan::InstallColima { .. } => "install_colima",
            Plan::Instructions => "instructions",
        }
    }

    /// The commands the action runs, shown before it starts.
    pub fn commands(&self) -> Vec<Vec<String>> {
        let s = |p: &Path| p.to_string_lossy().into_owned();
        match self {
            Plan::StartDesktop => vec![vec!["open".into(), "-a".into(), "Docker".into()]],
            Plan::StartColima { colima } => vec![vec![s(colima), "start".into()]],
            Plan::InstallColima { brew } => vec![
                vec![s(brew), "install".into(), "colima".into(), "docker".into()],
                vec![brew.with_file_name("colima").to_string_lossy().into_owned(), "start".into()],
            ],
            Plan::Ready | Plan::Instructions => vec![],
        }
    }
}

/// The action to offer, from the facts alone.
pub fn plan_for(f: &Facts) -> Plan {
    if f.ready {
        Plan::Ready
    } else if f.macos && f.desktop_app {
        Plan::StartDesktop
    } else if let Some(c) = &f.colima {
        Plan::StartColima { colima: c.clone() }
    } else if f.macos && f.docker_cli.is_none() && f.brew.is_some() {
        Plan::InstallColima { brew: f.brew.clone().unwrap() }
    } else {
        Plan::Instructions
    }
}

/// Plain words for the person: (headline, explanation, button label).
pub fn words(f: &Facts, p: &Plan) -> (String, String, Option<&'static str>) {
    let why = "Geometer runs your project in containers: separate, isolated environments on this computer, so nothing \
               touches your own files. Containers need Docker or Colima, which are free.";
    match p {
        Plan::Ready => (
            match f.version.as_deref() {
                Some(v) => format!("Docker is ready: version {v}."),
                None => "Docker is ready.".into(),
            },
            "Geometer can run checks.".into(),
            None,
        ),
        Plan::StartDesktop => (
            "Docker Desktop is installed but not running.".into(),
            format!("{why} Geometer can start Docker Desktop for you. It usually takes under a minute."),
            Some("Start Docker Desktop"),
        ),
        Plan::StartColima { .. } => (
            "Colima is installed but not running.".into(),
            format!("{why} Geometer can start Colima for you. It usually takes about a minute."),
            Some("Start Colima"),
        ),
        Plan::InstallColima { .. } => (
            "Docker is not installed.".into(),
            format!(
                "{why} Geometer can install Colima and the Docker command line with Homebrew, then start Colima. Both \
                 are free and open source. It downloads a few hundred megabytes and usually takes a few minutes."
            ),
            Some("Install Colima"),
        ),
        Plan::Instructions => (
            if f.docker_cli.is_some() { "Docker is installed but not running." } else { "Docker is not installed." }
                .into(),
            if f.macos {
                format!(
                    "{why} Install Docker Desktop from docker.com (free for personal use and small companies), start it, then check \
                     again."
                )
            } else {
                format!(
                    "{why} Install Docker Engine with your system's package manager (see docs.docker.com/engine/install), \
                     start it, add your user to the docker group, then check again. Geometer does not run commands \
                     that need administrator rights."
                )
            },
            None,
        ),
    }
}

fn on_path(name: &str) -> Option<PathBuf> {
    let path = std::env::var_os("PATH")?;
    std::env::split_paths(&path).map(|d| d.join(name)).find(|p| p.is_file())
}

/// Tests and walkthroughs on a computer that has Docker: when `GEO_SETUP_SEARCH` is set (folders separated
/// like PATH), only those folders are searched, and Docker Desktop's app is taken as not installed.
fn search_override() -> Option<Vec<PathBuf>> {
    std::env::var_os("GEO_SETUP_SEARCH").map(|v| std::env::split_paths(&v).collect())
}

/// A program on PATH, or in the places Homebrew and Docker Desktop put it (a Desktop app started from
/// Finder does not have Homebrew's folder on its PATH).
pub fn find(name: &str) -> Option<PathBuf> {
    if let Some(dirs) = search_override() {
        return dirs.iter().map(|d| d.join(name)).find(|p| p.is_file());
    }
    on_path(name).or_else(|| {
        ["/opt/homebrew/bin", "/usr/local/bin", "/Applications/Docker.app/Contents/Resources/bin"]
            .iter()
            .map(|d| Path::new(d).join(name))
            .find(|p| p.is_file())
    })
}

/// Look at this computer (reads only).
pub fn facts() -> Facts {
    facts_from(docker::preflight())
}

/// The facts, given a `docker::preflight` answer already in hand (so it is asked only once).
pub fn facts_from(preflight: Result<String, String>) -> Facts {
    let macos = cfg!(target_os = "macos");
    let (ready, version, problem) = match preflight {
        Ok(v) => (true, Some(v), None),
        Err(e) => (false, None, Some(e)),
    };
    Facts {
        macos,
        ready,
        version,
        problem,
        docker_cli: find("docker"),
        desktop_app: macos && search_override().is_none() && Path::new("/Applications/Docker.app").is_dir(),
        colima: find("colima"),
        brew: find("brew"),
    }
}

/// Before anything else in a process: let checks find a runtime set up outside the usual places. If no
/// `DOCKER_HOST` is set and no standard socket exists but Colima's does, point `DOCKER_HOST` at it (the
/// container library does not look there); if `docker` is not on PATH but Homebrew's or Docker Desktop's
/// folder has it, add that folder. Must run before any thread starts.
pub fn adopt_runtime_env() {
    let home = std::env::var_os("HOME").map(PathBuf::from);
    if std::env::var_os("DOCKER_HOST").is_none() {
        let standard = ["/var/run/docker.sock".into()]
            .into_iter()
            .chain(home.iter().flat_map(|h| [h.join(".docker/run/docker.sock"), h.join(".docker/desktop/docker.sock")]))
            .any(|p: PathBuf| p.exists());
        if !standard && let Some(sock) = home.map(|h| h.join(".colima/default/docker.sock")).filter(|p| p.exists()) {
            // SAFETY: called at the start of main, before any other thread exists.
            unsafe { std::env::set_var("DOCKER_HOST", format!("unix://{}", sock.display())) };
        }
    }
    if on_path("docker").is_none()
        && let Some(dir) = find("docker").and_then(|p| p.parent().map(Path::to_path_buf))
    {
        let mut dirs: Vec<PathBuf> =
            std::env::var_os("PATH").map(|p| std::env::split_paths(&p).collect()).unwrap_or_default();
        dirs.push(dir);
        if let Ok(p) = std::env::join_paths(dirs) {
            // SAFETY: as above.
            unsafe { std::env::set_var("PATH", p) };
        }
    }
}

/// The status the workspace shows: the facts in words and the action on offer with its commands.
pub fn status() -> J {
    let f = facts();
    let p = plan_for(&f);
    let (headline, explanation, button) = words(&f, &p);
    json!({
        "ready": f.ready,
        "version": f.version,
        "problem": f.problem,
        "action": p.action(),
        "commands": p.commands().iter().map(|c| c.join(" ")).collect::<Vec<_>>(),
        "headline": headline,
        "explanation": explanation,
        "button": button,
        "job": job_state(),
    })
}

/// The command that offers the plan in a terminal: shows the exact commands, asks, runs them.
pub const FIX_COMMAND: &str = "geo doctor --fix";

/// For scripts, CI and assistants, which are never asked anything: what is wrong, then the one next action.
pub fn next_step_sentence(f: &Facts, p: &Plan) -> String {
    let (headline, explanation, _) = words(f, p);
    match p {
        Plan::Ready => headline,
        Plan::Instructions => format!("{headline} {explanation}"),
        _ => format!(
            "{headline} To set it up, run `{FIX_COMMAND}` in a terminal: it shows the exact commands and asks before it runs them."
        ),
    }
}

// ---- The confirmed action, in the background.

#[derive(Clone, Debug, Default)]
struct Job {
    state: String,
    phase: String,
    output: Vec<String>,
    error: Option<String>,
    started: Option<Instant>,
}

static JOB: Mutex<Option<Job>> = Mutex::new(None);

fn job_state() -> J {
    match JOB.lock().unwrap().as_ref() {
        None => json!({"state": "idle"}),
        Some(j) => json!({
            "state": j.state, "phase": j.phase, "error": j.error,
            "output": j.output.iter().rev().take(40).rev().collect::<Vec<_>>(),
            "seconds": j.started.map(|s| s.elapsed().as_secs()),
        }),
    }
}

fn update(f: impl FnOnce(&mut Job)) {
    if let Some(j) = JOB.lock().unwrap().as_mut() {
        f(j);
    }
}

/// Start the action on offer, if it is the one the person confirmed. Returns the job state.
pub fn start(confirmed: &str) -> Result<J, String> {
    let p = plan_for(&facts());
    if p.action() != confirmed {
        return Err(format!(
            "The situation changed since the page was shown (Geometer would now offer \"{}\"). Reload and try again.",
            p.action()
        ));
    }
    if matches!(p, Plan::Ready | Plan::Instructions) {
        return Err("There is nothing for Geometer to run here.".into());
    }
    {
        let mut g = JOB.lock().unwrap();
        if g.as_ref().is_some_and(|j| j.state == "running") {
            return Ok(job_state_locked(&g));
        }
        *g = Some(Job {
            state: "running".into(),
            phase: "Starting".into(),
            started: Some(Instant::now()),
            ..Default::default()
        });
    }
    std::thread::spawn(move || {
        let r = run(&p);
        update(|j| match r {
            Ok(()) => {
                j.state = "done".into();
                j.phase = "Docker is ready.".into();
            }
            Err(e) => {
                j.state = "failed".into();
                j.error = Some(e);
            }
        });
    });
    Ok(job_state())
}

/// What the action has done since `seen` output lines were taken: for a terminal that follows the job.
pub struct Follow {
    pub state: String,
    pub phase: String,
    pub error: Option<String>,
    pub new_lines: Vec<String>,
    pub seen: usize,
}

pub fn follow(seen: usize) -> Follow {
    match JOB.lock().unwrap().as_ref() {
        None => Follow { state: "idle".into(), phase: String::new(), error: None, new_lines: vec![], seen },
        Some(j) => Follow {
            state: j.state.clone(),
            phase: j.phase.clone(),
            error: j.error.clone(),
            new_lines: j.output.iter().skip(seen).cloned().collect(),
            seen: j.output.len(),
        },
    }
}

fn job_state_locked(g: &Option<Job>) -> J {
    g.as_ref().map(|j| json!({"state": j.state, "phase": j.phase})).unwrap_or(json!({"state": "idle"}))
}

fn run(p: &Plan) -> Result<(), String> {
    for (i, cmd) in p.commands().iter().enumerate() {
        let phase = match (p, i) {
            (Plan::StartDesktop, _) => "Starting Docker Desktop",
            (Plan::StartColima { .. }, _) => "Starting Colima (about a minute)",
            (Plan::InstallColima { .. }, 0) => "Installing Colima and the Docker command line with Homebrew",
            _ => "Starting Colima (about a minute)",
        };
        update(|j| j.phase = phase.into());
        stream(cmd)?;
    }
    update(|j| j.phase = "Waiting for Docker to answer".into());
    let t0 = Instant::now();
    loop {
        // A runtime installed or started just now: let this process find it too.
        if docker::preflight().is_ok() {
            return Ok(());
        }
        if t0.elapsed() > Duration::from_secs(180) {
            return Err(
                "Docker did not answer within 3 minutes. Open it yourself and check that it starts, then check again."
                    .into(),
            );
        }
        std::thread::sleep(Duration::from_secs(3));
    }
}

/// Run one command, keeping its output lines for the page.
fn stream(cmd: &[String]) -> Result<(), String> {
    let program = if cmd[0].contains('/') {
        PathBuf::from(&cmd[0])
    } else {
        find(&cmd[0]).unwrap_or_else(|| PathBuf::from(&cmd[0]))
    };
    let mut child = Command::new(&program)
        .args(&cmd[1..])
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .map_err(|e| format!("{} could not be started: {e}", cmd.join(" ")))?;
    let err = child.stderr.take().map(|e| {
        std::thread::spawn(move || {
            for l in BufReader::new(e).lines().map_while(Result::ok) {
                update(|j| j.output.push(l));
            }
        })
    });
    if let Some(out) = child.stdout.take() {
        for l in BufReader::new(out).lines().map_while(Result::ok) {
            update(|j| j.output.push(l));
        }
    }
    if let Some(h) = err {
        let _ = h.join();
    }
    let status = child.wait().map_err(|e| e.to_string())?;
    if status.success() {
        Ok(())
    } else {
        Err(format!(
            "{} stopped with an error (exit code {}). Its output is shown below.",
            cmd.join(" "),
            status.code().unwrap_or(-1)
        ))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn mac() -> Facts {
        Facts { macos: true, problem: Some("Docker is not installed".into()), ..Default::default() }
    }

    #[test]
    fn the_one_action_on_offer() {
        assert_eq!(plan_for(&Facts { ready: true, ..mac() }), Plan::Ready);
        // Docker Desktop installed and stopped: start it, even if Homebrew is there.
        let f = Facts { desktop_app: true, brew: Some("/opt/homebrew/bin/brew".into()), ..mac() };
        assert_eq!(plan_for(&f), Plan::StartDesktop);
        assert_eq!(plan_for(&f).commands(), vec![vec!["open", "-a", "Docker"]]);
        let f = Facts { colima: Some("/opt/homebrew/bin/colima".into()), ..mac() };
        assert_eq!(plan_for(&f).action(), "start_colima");
        // Nothing installed, Homebrew present: install Colima, then start it, with Homebrew's own colima.
        let f = Facts { brew: Some("/opt/homebrew/bin/brew".into()), ..mac() };
        let p = plan_for(&f);
        assert_eq!(p.action(), "install_colima");
        assert_eq!(
            p.commands(),
            vec![
                vec!["/opt/homebrew/bin/brew", "install", "colima", "docker"],
                vec!["/opt/homebrew/bin/colima", "start"]
            ]
        );
        // The Docker command line without a runtime Geometer knows: say what to do, run nothing.
        assert_eq!(
            plan_for(&Facts { docker_cli: Some("/usr/local/bin/docker".into()), brew: f.brew.clone(), ..mac() }),
            Plan::Instructions
        );
        // No Homebrew, or Linux: instructions only, never sudo.
        assert_eq!(plan_for(&mac()), Plan::Instructions);
        let linux = Facts { macos: false, brew: Some("/home/x/.linuxbrew/bin/brew".into()), ..Default::default() };
        assert_eq!(plan_for(&linux), Plan::Instructions);
        assert!(words(&linux, &Plan::Instructions).1.contains("does not run commands that need administrator rights"));
        for p in [
            Plan::StartDesktop,
            Plan::InstallColima { brew: "/b/brew".into() },
            Plan::StartColima { colima: "/c".into() },
        ] {
            assert!(p.commands().iter().flatten().all(|a| a != "sudo"));
        }
    }

    #[test]
    fn plain_words_are_full_sentences() {
        for p in [Plan::Ready, Plan::StartDesktop, Plan::InstallColima { brew: "/b".into() }, Plan::Instructions] {
            let (h, e, _) = words(&mac(), &p);
            assert!(h.ends_with('.') && e.ends_with('.'), "{h} / {e}");
        }
    }
}
