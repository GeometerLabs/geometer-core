//! Keeping a check needs a person at a terminal (D86 item 3, owner's decision 34).
//!
//! `geo regression keep` shows what will be kept and asks yes or no. Without a terminal on stdin it refuses, and
//! there is no flag or environment variable that skips the question. The finished check is synthetic (no container
//! ran), so a "yes" gets past the question and then stops where the problem has no recording to keep; what the
//! tests show is the question, the refusal and that "no" and "no terminal" keep nothing. Keeping itself is tested on
//! the library function (`geo_host::replay::keep_regression_with`) in the live replay cases.

#[path = "../../../crates/geo-host/tests/support/assessment_fixture.rs"]
mod fixture;

use fixture::*;
use geo_host::app::jobs;
use portable_pty::{CommandBuilder, PtySize, native_pty_system};
use std::io::{Read, Write};
use std::path::Path;
use std::process::{Command, Stdio};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

const FINDING: &str = "f-kp1000000-refund-at-most-once";

fn seeded() -> World {
    let w = world();
    finished_check(&w, "kp1", "refund rr-1 committed twice", jobs::CheckState::Completed);
    // Explore stores the rule version beside each problem; the synthetic check does not.
    let rules = geo_host::explore::declared_rules_file(&sample_rules()).unwrap();
    w.home.store.put_kv("finding-rules", FINDING, &geo_contracts::Canon::encode(&rules[0])).unwrap();
    w
}

/// The command, with stdin closed, as an assistant's shell would run it.
fn without_a_terminal(home: &Path, args: &[&str]) -> (i32, String, String) {
    let o = Command::new(env!("CARGO_BIN_EXE_geo"))
        .arg("--home")
        .arg(home)
        .args(args)
        .env_remove("GEO_YES")
        .stdin(Stdio::null())
        .output()
        .unwrap();
    (
        o.status.code().unwrap_or(-1),
        String::from_utf8_lossy(&o.stdout).into(),
        String::from_utf8_lossy(&o.stderr).into(),
    )
}

/// The command on a real pty, answering `answer` when it asks "[y/N]". Returns what was shown and the exit code.
fn in_a_terminal(home: &Path, args: &[&str], answer: &str) -> (String, u32) {
    let pair = native_pty_system().openpty(PtySize { rows: 40, cols: 200, pixel_width: 0, pixel_height: 0 }).unwrap();
    let mut cmd = CommandBuilder::new(env!("CARGO_BIN_EXE_geo"));
    cmd.arg("--home");
    cmd.arg(home);
    for a in args {
        cmd.arg(a);
    }
    let mut child = pair.slave.spawn_command(cmd).unwrap();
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

fn nothing_kept(w: &World) {
    assert!(
        !Path::new(&w.project.root).join(".geometer/regressions").exists(),
        "no check file is written without a yes"
    );
    assert!(w.home.store.list_kv(geo_host::replay::NS_REGRESSIONS).unwrap().is_empty());
}

#[test]
fn without_a_terminal_it_refuses_and_keeps_nothing() {
    let w = seeded();
    for extra in [&[][..], &["--allow", "retry=rejection"][..]] {
        let mut args = vec!["regression", "keep", FINDING];
        args.extend_from_slice(extra);
        let (code, out, err) = without_a_terminal(&w.home_path, &args);
        assert_ne!(code, 0, "{out}{err}");
        assert!(err.contains("needs you at a terminal") && err.contains("Nothing was kept"), "{err}");
        assert!(!out.contains("kept reg-"), "{out}");
    }
    // The old escape hatches are not there: no flag, and an environment variable changes nothing.
    let (code, _, err) = without_a_terminal(&w.home_path, &["regression", "keep", FINDING, "--yes"]);
    assert_eq!(code, 2, "an unknown flag is refused by the parser: {err}");
    let o = Command::new(env!("CARGO_BIN_EXE_geo"))
        .arg("--home")
        .arg(&w.home_path)
        .args(["regression", "keep", FINDING])
        .env("GEO_YES", "1")
        .env("CI", "1")
        .stdin(Stdio::null())
        .output()
        .unwrap();
    assert!(!o.status.success() && String::from_utf8_lossy(&o.stderr).contains("needs you at a terminal"));
    nothing_kept(&w);
}

#[test]
fn in_a_terminal_it_shows_what_will_be_kept_and_a_no_keeps_nothing() {
    let w = seeded();
    let (out, code) = in_a_terminal(&w.home_path, &["regression", "keep", FINDING], "n");
    assert_ne!(code, 0, "{out}");
    assert!(out.contains("Keep this problem as a check"), "{out}");
    assert!(out.contains("The rule it broke: refund-at-most-once"), "{out}");
    assert!(out.contains(".geometer/regressions"), "the folder is named\n{out}");
    assert!(out.contains("[y/N]") && out.contains("Nothing was kept"), "{out}");
    nothing_kept(&w);
}

#[test]
fn an_allowed_outcome_is_named_in_the_question() {
    let w = seeded();
    let (out, code) = in_a_terminal(&w.home_path, &["regression", "keep", FINDING, "--allow", "retry=rejection"], "no");
    assert_ne!(code, 0, "{out}");
    assert!(out.contains("You are allowing the outcome \"rejection\" at step retry"), "{out}");
    assert!(out.contains("your own decision"), "{out}");
    nothing_kept(&w);
}

#[test]
fn a_yes_goes_on_to_keep_and_stops_here_only_because_the_problem_has_no_recording() {
    let w = seeded();
    let (out, code) = in_a_terminal(&w.home_path, &["regression", "keep", FINDING], "y");
    assert_ne!(code, 0, "{out}");
    assert!(out.contains("[y/N]"), "{out}");
    assert!(
        !out.contains("Nothing was kept") && out.contains("recorded before live search"),
        "after the yes the keep itself ran and said why it cannot (a synthetic problem has no live search)\n{out}"
    );
    nothing_kept(&w);
}
