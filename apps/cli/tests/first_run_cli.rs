//! The first run on a computer without Docker (plan item U40), without touching the real one: `GEO_SETUP_SEARCH`
//! points the search for `docker`, `colima` and `brew` at a folder of fakes, and `PATH` has no real tools.
//!
//! - Scripts and CI (no terminal, or a CI variable) are never asked: they get the message with one next action and
//!   the usual exit code.
//! - In a terminal the plan is shown with its exact commands, "no" runs nothing, "yes" runs them and carries on.
//! - The installer prints one command when Docker is missing, and runs the setup only in a terminal.

use portable_pty::{CommandBuilder, PtySize, native_pty_system};
use std::io::{Read, Write};
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

const SYSTEM_PATH: &str = "/usr/bin:/bin";

fn script(path: &Path, body: &str) {
    std::fs::write(path, format!("#!/bin/sh\n{body}\n")).unwrap();
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o755)).unwrap();
    }
}

/// A computer with Homebrew and nothing else: `brew install` puts a Docker command line that answers only
/// after `colima start` into the same folder.
struct Fakes {
    dir: tempfile::TempDir,
}

impl Fakes {
    fn nothing() -> Fakes {
        Fakes { dir: tempfile::tempdir().unwrap() }
    }
    fn with_brew() -> Fakes {
        let f = Fakes::nothing();
        let b = f.bin();
        let running = f.dir.path().join("running");
        script(
            &f.dir.path().join("docker.shim"),
            &format!(
                "if [ -f '{r}' ]; then case \"$1\" in version) echo 27.0.1;; info) echo Colima;; esac; \
                 else echo 'Cannot connect to the Docker daemon at unix:///var/run/docker.sock. Is the docker daemon running?' >&2; exit 1; fi",
                r = running.display()
            ),
        );
        script(
            &f.dir.path().join("colima.shim"),
            &format!("echo 'starting colima (fake)'; touch '{}'", running.display()),
        );
        script(
            &b.join("brew"),
            &format!(
                "echo '==> installing colima and docker (fake)'; cp '{d}/docker.shim' '{b}/docker'; cp '{d}/colima.shim' '{b}/colima'",
                d = f.dir.path().display(),
                b = b.display()
            ),
        );
        f
    }
    fn bin(&self) -> PathBuf {
        let b = self.dir.path().join("bin");
        std::fs::create_dir_all(&b).unwrap();
        b
    }
    fn installed(&self) -> bool {
        self.bin().join("docker").exists()
    }
    fn apply(&self, c: &mut Command) {
        c.env("GEO_SETUP_SEARCH", self.bin()).env("PATH", SYSTEM_PATH).env_remove("CI").env_remove("GITHUB_ACTIONS");
    }
}

fn run(fakes: &Fakes, home: &Path, args: &[&str], envs: &[(&str, &str)]) -> (i32, String, String) {
    let mut c = Command::new(env!("CARGO_BIN_EXE_geo"));
    c.arg("--home").arg(home).args(args).stdin(Stdio::null());
    fakes.apply(&mut c);
    for (k, v) in envs {
        c.env(k, v);
    }
    let o = c.output().unwrap();
    (
        o.status.code().unwrap_or(-1),
        String::from_utf8_lossy(&o.stdout).into(),
        String::from_utf8_lossy(&o.stderr).into(),
    )
}

/// Run `cmd` in a terminal, answering `answer` when the output asks "[y/N]". Returns what was shown and the exit code.
fn in_terminal(mut cmd: CommandBuilder, answer: &str) -> (String, u32) {
    let pair = native_pty_system().openpty(PtySize { rows: 40, cols: 200, pixel_width: 0, pixel_height: 0 }).unwrap();
    let mut child = pair.slave.spawn_command(std::mem::replace(&mut cmd, CommandBuilder::new("true"))).unwrap();
    drop(pair.slave);
    let mut reader = pair.master.try_clone_reader().unwrap();
    let mut writer = pair.master.take_writer().unwrap();
    let seen = Arc::new(Mutex::new(String::new()));
    let s2 = seen.clone();
    let t = std::thread::spawn(move || {
        let mut buf = [0u8; 4096];
        while let Ok(n) = reader.read(&mut buf) {
            if n == 0 {
                break;
            }
            s2.lock().unwrap().push_str(&String::from_utf8_lossy(&buf[..n]));
        }
    });
    let t0 = Instant::now();
    let mut answered = false;
    let code = loop {
        if !answered && seen.lock().unwrap().contains("[y/N]") {
            writer.write_all(format!("{answer}\n").as_bytes()).unwrap();
            writer.flush().unwrap();
            answered = true;
        }
        if let Some(st) = child.try_wait().unwrap() {
            break st.exit_code();
        }
        assert!(t0.elapsed() < Duration::from_secs(120), "timed out:\n{}", seen.lock().unwrap());
        std::thread::sleep(Duration::from_millis(100));
    };
    drop(writer);
    let _ = t.join();
    let out = seen.lock().unwrap().replace('\r', "");
    (out, code)
}

fn geo_in_terminal(fakes: &Fakes, home: &Path, args: &[&str]) -> CommandBuilder {
    let mut c = CommandBuilder::new(env!("CARGO_BIN_EXE_geo"));
    c.arg("--home");
    c.arg(home);
    c.args(args);
    c.env("GEO_SETUP_SEARCH", fakes.bin());
    c.env("PATH", SYSTEM_PATH);
    c.env_remove("CI");
    c.env_remove("GITHUB_ACTIONS");
    c
}

#[test]
fn scripts_get_one_next_action_and_the_usual_exit_code() {
    let (fakes, home) = (Fakes::with_brew(), tempfile::tempdir().unwrap());
    let (code, out, _) = run(&fakes, home.path(), &["doctor"], &[]);
    assert_eq!(code, 1, "{out}");
    assert!(out.contains("Docker is not installed.") && out.contains("`geo doctor --fix`"), "{out}");
    assert!(!out.contains("try again"), "one next action, not two: {out}");

    // A check on a project that needs containers: exit 3, the same sentence, no report noise.
    let (c, p, _) = run(&fakes, home.path(), &["practice"], &[]);
    assert_eq!(c, 0, "{p}");
    let dir = p.split("is at ").nth(1).unwrap().lines().next().unwrap().trim().to_string();
    let (code, out, _) = run(&fakes, home.path(), &["check", &dir], &[]);
    assert_eq!(code, 3, "{out}");
    assert!(out.contains("Docker is not installed. To set it up, run `geo doctor --fix`"), "{out}");
    assert!(!out.contains("Tried:") && !out.contains("Next: run  geo doctor"), "{out}");
    assert!(!fakes.installed(), "nothing was run");

    // CI is never asked, whatever the terminal: a variable is enough.
    let (code, out, _) = run(&fakes, home.path(), &["ci", &dir], &[("CI", "true")]);
    assert_eq!(code, 3, "{out}");
    assert!(out.contains("COULD NOT RUN Docker is not installed. To set it up, run `geo doctor --fix`"), "{out}");
    assert!(
        !out.contains("what Guard does with each action after"),
        "a run that never started has nothing to say about Guard: {out}"
    );

    // Nothing Geometer can run (no Homebrew): the instructions are the one next action.
    let (code, out, _) = run(&Fakes::nothing(), home.path(), &["doctor"], &[]);
    assert_eq!(code, 1);
    assert!(out.contains("Install Docker Desktop from docker.com") || out.contains("Install Docker Engine"), "{out}");
}

#[test]
fn in_a_terminal_no_runs_nothing() {
    let (fakes, home) = (Fakes::with_brew(), tempfile::tempdir().unwrap());
    let (out, code) = in_terminal(geo_in_terminal(&fakes, home.path(), &["doctor", "--fix"]), "n");
    assert!(out.contains("Geometer would run these commands") && out.contains("brew install colima docker"), "{out}");
    assert!(out.contains("Run them now? [y/N]") && out.contains("Nothing was run"), "{out}");
    assert!(!out.contains("sudo "), "{out}");
    assert_eq!(code, 1, "{out}");
    assert!(!fakes.installed(), "answering no must not run the commands");
}

#[test]
fn in_a_terminal_yes_runs_the_commands_and_carries_on() {
    let (fakes, home) = (Fakes::with_brew(), tempfile::tempdir().unwrap());
    let (out, code) = in_terminal(geo_in_terminal(&fakes, home.path(), &["doctor", "--fix"]), "y");
    assert!(out.contains("installing colima and docker (fake)") && out.contains("starting colima (fake)"), "{out}");
    assert!(out.contains("Docker is ready."), "{out}");
    // The command then ran again, and Docker answers.
    assert!(out.contains("Docker 27.0.1") && out.contains("is running"), "{out}");
    assert_eq!(code, 0, "{out}");
    assert!(fakes.installed());
}

// ---------------------------------------------------------------------------------------------- the installer

fn installer() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../tools/release/install.sh").canonicalize().unwrap()
}

#[cfg(unix)]
fn running_as_root() -> bool {
    // SAFETY: geteuid is a plain POSIX call with no preconditions.
    unsafe { libc::geteuid() == 0 }
}

#[cfg(not(unix))]
fn running_as_root() -> bool {
    false
}

/// An unpacked download whose `geo` is a script: it logs what it was asked and answers `doctor` as given.
fn package(docker_missing: bool) -> (tempfile::TempDir, PathBuf) {
    let d = tempfile::tempdir().unwrap();
    let log = d.path().join("calls.log");
    let p = d.path().join("pkg");
    for sub in ["bin", "adapters", "share"] {
        std::fs::create_dir_all(p.join(sub)).unwrap();
    }
    std::fs::write(p.join("VERSION"), "0.0.0-test\n").unwrap();
    std::fs::write(p.join("uninstall.sh"), "#!/bin/sh\n").unwrap();
    std::fs::copy(installer(), p.join("install.sh")).unwrap();
    let doctor = if docker_missing {
        "echo 'needs you  Docker: Docker is not installed. To set it up, run `geo doctor --fix` in a terminal.'; exit 1"
    } else {
        "exit 0"
    };
    script(
        &p.join("bin/geo"),
        &format!(
            "echo \"$@\" >> '{log}'\nwhile [ \"$1\" = --home ]; do shift 2; done\n\
             case \"$1 $2\" in 'bundle verify') exit 0;; 'doctor --fix') echo FIXING; exit 0;; esac\n\
             case \"$1\" in doctor) {doctor};; esac",
            log = log.display()
        ),
    );
    #[cfg(unix)]
    if running_as_root() {
        // Inside a root container (e.g. Linux CI runner), install.sh refuses uid 0, so the test drops
        // to an ordinary unprivileged user (nobody, 65534:65534). Make the temp tree traversable/writable by it.
        use std::os::unix::fs::PermissionsExt;
        std::fs::write(&log, "").unwrap();
        std::fs::set_permissions(d.path(), std::fs::Permissions::from_mode(0o777)).unwrap();
        std::fs::set_permissions(&log, std::fs::Permissions::from_mode(0o666)).unwrap();
        for dir in [p.clone(), p.join("bin"), p.join("adapters"), p.join("share")] {
            std::fs::set_permissions(dir, std::fs::Permissions::from_mode(0o755)).unwrap();
        }
        for file in [p.join("VERSION"), p.join("uninstall.sh"), p.join("install.sh")] {
            std::fs::set_permissions(file, std::fs::Permissions::from_mode(0o644)).unwrap();
        }
    }
    (d, log)
}

fn install(pkg: &Path, prefix: &Path, home: &Path) -> Command {
    let mut c = Command::new("sh");
    c.arg(pkg.join("install.sh")).arg("--prefix").arg(prefix).arg("--home").arg(home);
    c.env("PATH", SYSTEM_PATH).env_remove("CI");
    #[cfg(unix)]
    if running_as_root() {
        use std::os::unix::process::CommandExt;
        c.uid(65534).gid(65534);
        if let Some(parent) = pkg.parent() {
            c.env("HOME", parent);
        }
    }
    c
}

#[test]
fn the_installer_prints_the_one_command_when_docker_is_missing_and_runs_nothing_in_a_pipe() {
    let (d, log) = package(true);
    let (prefix, home) = (d.path().join("prefix"), d.path().join("home"));
    let o = install(&d.path().join("pkg"), &prefix, &home).stdin(Stdio::null()).output().unwrap();
    let out = String::from_utf8_lossy(&o.stdout);
    assert!(o.status.success(), "{out}");
    assert!(out.contains("installed in"), "{out}");
    assert!(out.contains("One more step") && out.contains("doctor --fix"), "{out}");
    assert!(!out.contains("needs you  Docker"), "the detail is not repeated: {out}");
    assert!(!std::fs::read_to_string(&log).unwrap().contains("doctor --fix"), "a pipe is never set up for");
    // The PATH step is one command to paste.
    assert!(out.contains("echo 'export PATH="), "{out}");
}

#[test]
fn the_installer_says_nothing_about_docker_when_it_is_ready() {
    let (d, _) = package(false);
    let o = install(&d.path().join("pkg"), &d.path().join("prefix"), &d.path().join("home")).output().unwrap();
    let out = String::from_utf8_lossy(&o.stdout);
    assert!(o.status.success() && !out.contains("Docker") && !out.contains("One more step"), "{out}");
}

#[test]
fn the_installer_offers_the_setup_in_a_terminal() {
    let (d, log) = package(true);
    let (prefix, home) = (d.path().join("prefix"), d.path().join("home"));
    let script_path = d.path().join("pkg/install.sh");
    let mut cmd = if running_as_root() {
        // Drop root inside the PTY child so install.sh runs as an ordinary user (D104).
        if Path::new("/usr/bin/setpriv").exists() || Path::new("/bin/setpriv").exists() {
            let mut c = CommandBuilder::new("setpriv");
            c.args(["--reuid=65534", "--regid=65534", "--clear-groups", "sh"]);
            c.arg(&script_path);
            c.args(["--prefix", prefix.to_str().unwrap(), "--home", home.to_str().unwrap()]);
            c.env("HOME", d.path());
            c
        } else {
            let mut c = CommandBuilder::new("su");
            c.args([
                "-s",
                "/bin/sh",
                "nobody",
                "-c",
                &format!(
                    "sh '{}' --prefix '{}' --home '{}'",
                    script_path.display(),
                    prefix.display(),
                    home.display()
                ),
            ]);
            c.env("HOME", d.path());
            c
        }
    } else {
        let mut c = CommandBuilder::new("sh");
        c.arg(&script_path);
        c.args(["--prefix", prefix.to_str().unwrap(), "--home", home.to_str().unwrap()]);
        c
    };
    cmd.env("PATH", SYSTEM_PATH);
    cmd.env_remove("CI");
    let (out, code) = in_terminal(cmd, "n");
    assert_eq!(code, 0, "{out}");
    assert!(out.contains("you will see the exact commands first") && out.contains("FIXING"), "{out}");
    assert!(std::fs::read_to_string(&log).unwrap().contains("doctor --fix"));
}
