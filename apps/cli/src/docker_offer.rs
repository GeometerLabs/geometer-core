//! Docker where a command needs it, for someone who has never used it (plan item U40).
//!
//! The plan is the workspace card's (`geo_host::docker_setup`): start Docker Desktop or Colima, or install
//! Colima and the Docker command line with Homebrew; never sudo; instructions only on Linux or without
//! Homebrew. In a terminal this shows the exact commands, asks "Run them now? [y/N]", runs them and continues
//! the original command. Scripts and CI are never asked anything: they get the message and the one next
//! action, and the command's usual exit code.

use anyhow::{Result, bail};
use geo_host::docker_setup::{self as ds, Facts, Plan};
use std::io::{BufRead, IsTerminal, Write};
use std::time::Duration;

/// Set on the command that runs again after a setup, so it never asks twice.
const OFFERED: &str = "GEO_DOCKER_OFFERED";

/// Environment variables that mark a CI system (any non-empty value except "false" or "0").
const CI_VARS: [&str; 7] = ["CI", "GITHUB_ACTIONS", "GITLAB_CI", "BUILDKITE", "CIRCLECI", "JENKINS_URL", "TF_BUILD"];

/// Ask only when a person is there: both ends are a terminal and this is not CI.
pub fn may_prompt(stdin_tty: bool, stdout_tty: bool, ci: bool) -> bool {
    stdin_tty && stdout_tty && !ci
}

pub fn in_ci(get: &dyn Fn(&str) -> Option<String>) -> bool {
    CI_VARS.iter().any(|k| get(k).is_some_and(|v| !matches!(v.trim(), "" | "0" | "false")))
}

/// Whether this process may ask. `quiet` is a machine-readable run (`--json`), which is never asked.
pub fn interactive(quiet: bool) -> bool {
    !quiet
        && std::env::var_os(OFFERED).is_none()
        && may_prompt(
            std::io::stdin().is_terminal(),
            std::io::stdout().is_terminal(),
            in_ci(&|k| std::env::var(k).ok()),
        )
}

/// What the person is shown before anything runs: what is wrong, why it matters, the exact commands.
pub fn render_plan(f: &Facts, p: &Plan) -> String {
    let (headline, explanation, _) = ds::words(f, p);
    let mut o = format!("{headline}\n{explanation}\n");
    let cmds = p.commands();
    if !cmds.is_empty() {
        o.push_str("\nGeometer would run these commands (it never uses sudo):\n");
        for c in &cmds {
            o.push_str(&format!("  {}\n", c.join(" ")));
        }
    }
    o
}

pub fn is_yes(answer: &str) -> bool {
    matches!(answer.trim().to_ascii_lowercase().as_str(), "y" | "yes")
}

/// The message for a script, CI or an assistant: what is wrong and the one next action.
pub fn script_message(f: &Facts) -> String {
    ds::next_step_sentence(f, &ds::plan_for(f))
}

/// True when a finished check report failed because Docker is missing or stopped.
pub fn report_blocked_by_docker(j: &serde_json::Value) -> bool {
    j["outcome"] == "infrastructure_failure"
        && j["infrastructure"]
            .as_array()
            .is_some_and(|a| a.iter().filter_map(|m| m.as_str()).any(geo_host::docker::is_missing_or_stopped))
}

/// What happened when the plan was offered.
#[derive(Debug, PartialEq)]
pub enum Offer {
    /// Docker answered after the commands ran: carry on.
    Ready,
    /// The person said no, or there is nothing Geometer can run: the message to show.
    Declined(String),
}

/// Show the plan, ask, run the commands and follow them. `input` and `out` are the terminal.
pub fn offer(f: &Facts, input: &mut dyn BufRead, out: &mut dyn Write) -> Result<Offer> {
    let plan = ds::plan_for(f);
    if matches!(plan, Plan::Ready) {
        return Ok(Offer::Ready);
    }
    write!(out, "{}", render_plan(f, &plan))?;
    if matches!(plan, Plan::Instructions) {
        return Ok(Offer::Declined("Nothing was run: Geometer has no command it can run on this computer.".into()));
    }
    write!(out, "\nRun them now? [y/N] ")?;
    out.flush()?;
    let mut a = String::new();
    input.read_line(&mut a)?;
    if !is_yes(&a) {
        return Ok(Offer::Declined(format!(
            "Nothing was run. When you are ready, run `{}` again to set Docker up.",
            ds::FIX_COMMAND
        )));
    }
    ds::start(plan.action()).map_err(anyhow::Error::msg)?;
    let mut seen = 0;
    let mut phase = String::new();
    loop {
        let fl = ds::follow(seen);
        seen = fl.seen;
        if fl.state == "running" && fl.phase != phase && fl.phase != "Starting" {
            writeln!(out, "\n{}...", fl.phase.trim_end_matches('.'))?;
            phase = fl.phase.clone();
        }
        for l in &fl.new_lines {
            writeln!(out, "  {l}")?;
        }
        out.flush()?;
        match fl.state.as_str() {
            "done" => {
                writeln!(out, "\nDocker is ready.")?;
                return Ok(Offer::Ready);
            }
            "failed" => {
                let e = fl.error.unwrap_or_default().replace("shown below", "shown above");
                return Ok(Offer::Declined(format!("{e} Fix what it says, then run `{}` again.", ds::FIX_COMMAND)));
            }
            _ => std::thread::sleep(Duration::from_millis(500)),
        }
    }
}

/// Run the original command again, now that Docker answers (a runtime set up just now is found when a
/// process starts, so the command starts fresh rather than carrying on in this one).
fn run_again() -> Result<i32> {
    let exe = std::env::current_exe()?;
    let mut cmd = std::process::Command::new(exe);
    cmd.args(std::env::args_os().skip(1)).env(OFFERED, "1");
    #[cfg(unix)]
    {
        use std::os::unix::process::CommandExt;
        let e = cmd.exec();
        bail!("Docker is ready, but `geo` could not start the command again ({e}). Run the same command once more.")
    }
    #[cfg(not(unix))]
    {
        Ok(cmd.status()?.code().unwrap_or(3))
    }
}

/// `f` says Docker is not ready: offer, or fail. Returns only to say "carry on"; otherwise it does not return
/// Ok (it starts the command again, or gives the message).
pub fn settle(f: &Facts, quiet: bool) -> Result<()> {
    // Nothing to run (Linux, no Homebrew): the instructions are the message.
    if !interactive(quiet) || matches!(ds::plan_for(f), Plan::Instructions) {
        bail!("{}", script_message(f));
    }
    let stdin = std::io::stdin();
    match offer(f, &mut stdin.lock(), &mut std::io::stdout())? {
        Offer::Ready => {
            let code = run_again()?;
            std::process::exit(code);
        }
        Offer::Declined(m) => bail!("{m}"),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::path::PathBuf;

    fn mac() -> Facts {
        Facts { macos: true, problem: Some("Docker is not installed".into()), ..Default::default() }
    }

    #[test]
    fn only_a_person_at_a_terminal_is_asked() {
        assert!(may_prompt(true, true, false));
        assert!(!may_prompt(false, true, false), "input is piped");
        assert!(!may_prompt(true, false, false), "output is piped");
        assert!(!may_prompt(true, true, true), "CI is never asked, even with a terminal");
    }

    #[test]
    fn ci_systems_are_recognised_by_their_variables() {
        let with = |k: &'static str, v: &'static str| move |q: &str| (q == k).then(|| v.to_string());
        assert!(in_ci(&with("CI", "true")));
        assert!(in_ci(&with("GITHUB_ACTIONS", "true")));
        assert!(!in_ci(&with("CI", "false")));
        assert!(!in_ci(&with("CI", "")));
        assert!(!in_ci(&|_| None));
    }

    #[test]
    fn the_plan_shows_the_exact_commands_and_never_sudo() {
        let f = Facts { brew: Some(PathBuf::from("/opt/homebrew/bin/brew")), ..mac() };
        let p = ds::plan_for(&f);
        let t = render_plan(&f, &p);
        assert!(t.starts_with("Docker is not installed."), "{t}");
        assert!(t.contains("  /opt/homebrew/bin/brew install colima docker\n"), "{t}");
        assert!(t.contains("  /opt/homebrew/bin/colima start\n"), "{t}");
        assert!(t.contains("never uses sudo") && !t.contains("sudo "), "{t}");
        let f = Facts { desktop_app: true, ..mac() };
        assert!(render_plan(&f, &ds::plan_for(&f)).contains("  open -a Docker\n"));
        // Nothing Geometer can run: instructions only, no commands, no question.
        let t = render_plan(&mac(), &Plan::Instructions);
        assert!(!t.contains("commands") && t.contains("docker.com"), "{t}");
    }

    #[test]
    fn answers_are_yes_only_for_yes() {
        for y in ["y", "Y", "yes", " YES \n"] {
            assert!(is_yes(y), "{y:?}");
        }
        for n in ["", "n", "no", "maybe", "\n"] {
            assert!(!is_yes(n), "{n:?}");
        }
    }

    #[test]
    fn saying_no_runs_nothing_and_names_the_one_next_action() {
        let f = Facts { brew: Some(PathBuf::from("/opt/homebrew/bin/brew")), ..mac() };
        let mut out = Vec::new();
        let r = offer(&f, &mut "n\n".as_bytes(), &mut out).unwrap();
        let shown = String::from_utf8(out).unwrap();
        assert!(shown.contains("Run them now? [y/N]"), "{shown}");
        match r {
            Offer::Declined(m) => assert!(m.contains("geo doctor --fix") && m.contains("Nothing was run"), "{m}"),
            Offer::Ready => panic!("said no"),
        }
    }

    #[test]
    fn scripts_get_the_message_and_one_next_action() {
        let f = Facts { brew: Some(PathBuf::from("/opt/homebrew/bin/brew")), ..mac() };
        let m = script_message(&f);
        assert!(m.starts_with("Docker is not installed.") && m.contains("`geo doctor --fix`"), "{m}");
        assert_eq!(m.matches('`').count(), 2, "exactly one command: {m}");
        // Instructions are the one next action when nothing can be run.
        assert!(script_message(&mac()).contains("docker.com"));
        assert!(!interactive(true), "--json is never asked");
    }

    #[test]
    fn a_report_blocked_by_docker_is_recognised() {
        let j = serde_json::json!({"outcome": "infrastructure_failure", "infrastructure": [
            "Docker is not running, so nothing was started. Start Docker and try again."]});
        assert!(report_blocked_by_docker(&j));
        let j = serde_json::json!({"outcome": "infrastructure_failure", "infrastructure": ["Couldn't run: npm test"]});
        assert!(!report_blocked_by_docker(&j));
        assert!(!report_blocked_by_docker(&serde_json::json!({"outcome": "passed"})));
    }
}
