//! `geo status [path]`: the trust summary of a project in plain words (ADR-0048, plan section 9): what each action
//! Guard does with it now, what would turn Guard on, the three gauges, and the single next step with the command for it.
//! It prints the trust summary from the host call (`geo_host::trust`), and changes nothing but the host's
//! own records (the project is listed, and read once if it was never looked at).

use anyhow::{Context, Result};
use geo_host::Home;
use serde_json::Value as J;
use std::path::{Path, PathBuf};

fn s(v: &J) -> &str {
    v.as_str().unwrap_or("")
}

fn ago(at: Option<u64>, now: u64) -> String {
    let Some(at) = at else { return "never checked".into() };
    let secs = now.saturating_sub(at) / 1000;
    match secs {
        0..=59 => "checked just now".into(),
        60..=3599 => format!("checked {} min ago", secs / 60),
        3600..=86_399 => format!("checked {} h ago", secs / 3600),
        _ => format!("checked {} days ago", secs / 86_400),
    }
}

fn mark(state: &str) -> &'static str {
    match state {
        "met" => "[met]            ",
        "missing" => "[missing]        ",
        "not_enough_evidence" => "[not enough yet] ",
        _ => "[unknown]        ",
    }
}

/// The command that does what the next step says. A step no command does says so.
pub fn command_for(next: &J, path: &str) -> String {
    let problem = s(&next["link"]).rsplit('/').next().unwrap_or("").to_string();
    match s(&next["kind"]) {
        "inspect" => format!("geo inspect {path}"),
        "answer" => format!("geo onboard {path}   (answer with --answer <id>=<text>)"),
        "check" => format!("geo check {path}"),
        "follow" => format!("geo status {path}   (a check is running: run this again when it has finished)"),
        "fix" => format!("geo verify {problem}   (after you change the code)"),
        "read_problem" => format!("geo replay {problem}   (shows the problem again, from a clean start)"),
        "keep" => format!("geo regression keep {}", problem),
        "certificate" => format!("geo assessment create --path {path}"),
        "recheck" => format!("geo check {path}"),
        "shadow" => format!("geo guard setup {path}"),
        _ => format!("geo status {path}   (what Guard does with each action is listed above)"),
    }
}

/// The summary as text.
pub fn render(v: &J, path: &str) -> String {
    let mut o = String::new();
    let now = v["generated_ms"].as_u64().unwrap_or(0);
    o.push_str(&format!("{}  ({})\n", s(&v["project"]["name"]), s(&v["project"]["root"])));
    for n in v["notes"].as_array().into_iter().flatten() {
        o.push_str(&format!("Note: {}\n", s(n)));
    }

    o.push_str("\nAgents\n");
    for a in v["agents"].as_array().into_iter().flatten() {
        let tasks = a["tasks"].as_array().map(|t| t.iter().map(s).collect::<Vec<_>>().join(", ")).unwrap_or_default();
        let open = a["open_problems"].as_u64().unwrap_or(0);
        o.push_str(&format!(
            "  {}{}: {} open problem{}, {}\n",
            s(&a["name"]),
            if tasks.is_empty() { String::new() } else { format!(" (tasks: {tasks})") },
            open,
            if open == 1 { "" } else { "s" },
            ago(a["last_checked_ms"].as_u64(), now)
        ));
    }

    o.push_str("\nWhat Guard does with each action now\n");
    let actions = v["actions"].as_array().cloned().unwrap_or_default();
    if actions.is_empty() {
        o.push_str(
            "  No action that changes something outside the project was found, so there is nothing for Guard to watch yet.\n",
        );
    }
    for a in &actions {
        // Two readings only: 0 nothing watched or stopped, 1 Guard is on. What Guard actually does with the action
        // (watching only, or stopping calls) is Guard's own sentence, so it is shown as it is rather than re-derived.
        let lvl = a["level"]["current"].as_u64().unwrap_or(0) as usize;
        let name = geo_host::trust::LEVEL_NAMES[lvl.min(1)];
        o.push_str(&format!("  {}: level {lvl}, {name}\n    {}\n", s(&a["plain"]), s(&a["guard"]["words"])));
        // An action nothing watches yet shows what turns Guard on; at level 1 there is nothing more to work toward.
        let nl = &a["next_level"];
        if nl.is_object() {
            for c in nl["conditions"].as_array().into_iter().flatten() {
                o.push_str(&format!("      {}{}\n", mark(s(&c["state"])), s(&c["plain"])));
                if c["state"] != "met"
                    && let Some(e) = c["evidence"].as_str()
                {
                    o.push_str(&format!("                         {e}\n"));
                }
            }
        }
    }

    let g = &v["gauges"];
    o.push_str(&format!("\nLatest check: {}\n", s(&g["assessment"]["words"])));
    // The integrity and applicability gauges say something only once a certificate exists.
    if s(&g["integrity"]["words"]).starts_with("No certificate") {
        o.push_str("No certificate yet.\n");
    } else {
        o.push_str("\nCertificate\n");
        o.push_str(&format!("  Unchanged since issued: {}\n", s(&g["integrity"]["words"])));
        o.push_str(&format!("  Still applies:          {}\n", s(&g["applicability"]["words"])));
    }

    if let Some(m) = v["situations"].as_object() {
        let (mut held, mut broke, mut untried) = (0, 0, 0);
        for r in m["rows"].as_array().into_iter().flatten() {
            for c in r["cells"].as_array().into_iter().flatten() {
                match s(&c["state"]) {
                    "held" => held += 1,
                    "broke" => broke += 1,
                    "untried" => untried += 1,
                    _ => {}
                }
            }
        }
        o.push_str(&format!(
            "\nFaults tried by the latest check: {held} held, {broke} broke, {untried} not tried yet. Each is a coarse summary of one action and one kind of fault, within the check's budget.\n"
        ));
    }

    let n = &v["next"];
    o.push_str(&format!("\nNext: {}\n  {}\n  Command: {}\n", s(&n["label"]), s(&n["words"]), command_for(n, path)));
    if let Some(why) = n["why"].as_str() {
        o.push_str(&format!("  Why: {why}\n"));
    }
    o
}

/// A few lines for bare `geo`: the project, how the latest check went, and the next step with its command.
pub fn render_compact(v: &J, path: &str) -> String {
    let n = &v["next"];
    format!(
        "{}  ({})\n{}\n\nNext: {}\n  {}\n  Run: {}\n\nMore: geo --help\n",
        s(&v["project"]["name"]),
        s(&v["project"]["root"]),
        s(&v["gauges"]["assessment"]["words"]),
        s(&n["label"]),
        s(&n["words"]),
        command_for(n, path)
    )
}

/// The text for bare `geo` run in `dir`: a short status when Geometer already knows the folder as a project,
/// otherwise a short welcome. Reads only; it never lists a folder as a project and never creates the home.
pub fn bare(home_dir: &Option<PathBuf>, dir: &Path) -> String {
    let welcome = || {
        "Geometer, the action-assurance engine for autonomous agents.\n\
         Start here:\n  geo practice --check   see a first result on a practice agent\n  geo check      check this folder\n\
         All commands: geo help --all\n"
            .to_string()
    };
    let dir_home = home_dir.clone().unwrap_or_else(Home::default_dir);
    if !dir_home.is_dir() {
        return welcome();
    }
    let known = (|| -> Result<Option<J>> {
        let h = Home::open(&dir_home)?;
        let root = dir.canonicalize()?;
        let Some(p) = geo_host::app::projects(&h)?.into_iter().find(|p| Path::new(&p.root) == root) else {
            return Ok(None);
        };
        Ok(Some(geo_host::trust::view(&h, &p.id)?))
    })();
    match known {
        Ok(Some(v)) => render_compact(&v, "."),
        _ => welcome(),
    }
}

/// What Guard does with each action after a run, short and plain, for `geo ci`: per effectful action its level now and,
/// for its next level, the conditions met, missing and not known yet, then the trust summary's next step.
/// A condition that is not known is never counted as met. Built from the trust summary (`geo status` shows the same).
pub fn progress(v: &J, path: &str) -> J {
    let actions: Vec<J> = v["actions"]
        .as_array()
        .into_iter()
        .flatten()
        .map(|a| {
            let lvl = a["level"]["current"].as_u64().unwrap_or(0);
            let nl = &a["next_level"];
            let next = nl.is_object().then(|| {
                let (mut met, mut missing, mut unknown) = (vec![], vec![], vec![]);
                for c in nl["conditions"].as_array().into_iter().flatten() {
                    let line = serde_json::json!({"plain": c["plain"], "evidence": c["evidence"]});
                    match s(&c["state"]) {
                        "met" => met.push(line),
                        "missing" => missing.push(line),
                        _ => unknown.push(line),
                    }
                }
                let n = nl["level"].as_u64().unwrap_or(0);
                serde_json::json!({"level": n, "name": geo_host::trust::LEVEL_NAMES[(n as usize).min(1)],
                    "ready": nl["ready"] == true, "met": met, "missing": missing, "unknown": unknown})
            });
            serde_json::json!({"id": a["id"], "plain": a["plain"],
                "level": {"current": lvl, "name": geo_host::trust::LEVEL_NAMES[(lvl as usize).min(1)]},
                "next_level": next})
        })
        .collect();
    let n = &v["next"];
    serde_json::json!({"actions": actions,
        "next": {"kind": n["kind"], "label": n["label"], "words": n["words"], "command": command_for(n, path)}})
}

/// [`progress`] as a few plain lines.
pub fn render_progress(p: &J) -> String {
    let mut o = String::from("what Guard does with each action after this run:\n");
    let actions = p["actions"].as_array().cloned().unwrap_or_default();
    if actions.is_empty() {
        o.push_str(
            "  no action that changes something outside the project was found, so there is nothing for Guard to watch yet\n",
        );
    }
    let names = |l: &J| l.as_array().into_iter().flatten().map(|c| s(&c["plain"]).to_string()).collect::<Vec<_>>();
    for a in &actions {
        let lvl = a["level"]["current"].as_u64().unwrap_or(0);
        o.push_str(&format!("  {}: level {lvl}, {}", s(&a["plain"]), s(&a["level"]["name"])));
        let nl = &a["next_level"];
        if !nl.is_object() {
            o.push_str(" (nothing more to work toward)\n");
            continue;
        }
        let count = |k: &str| nl[k].as_array().map_or(0, Vec::len);
        o.push_str(&format!(
            "; to turn Guard on ({}, {}): {} met, {} missing, {} not known yet{}\n",
            nl["level"],
            s(&nl["name"]),
            count("met"),
            count("missing"),
            count("unknown"),
            if nl["ready"] == true { " (its evidence is in place)" } else { "" }
        ));
        for (word, k) in [("missing", "missing"), ("not known yet", "unknown")] {
            for c in names(&nl[k]) {
                o.push_str(&format!("      {word}: {c}\n"));
            }
        }
    }
    let n = &p["next"];
    o.push_str(&format!("  next: {}. {}\n  command: {}\n", s(&n["label"]), s(&n["words"]), s(&n["command"])));
    o
}

/// The progress for `geo ci`, or the reason it could not be read. Reading it never changes the run's outcome.
pub fn progress_for(home: &Home, root: &Path) -> J {
    match geo_host::app::open_project(home, root, None).and_then(|p| geo_host::trust::view(home, &p.id)) {
        Ok(v) => progress(&v, &root.display().to_string()),
        Err(e) => serde_json::json!({"error": format!("{e:#}"), "actions": []}),
    }
}

/// The trust summary of the project at `path` (what `geo status --json` prints). `say` gets the one line about
/// the first look at a project nobody has opened.
pub fn view(h: &Home, path: &Path, say: &dyn Fn(&str)) -> Result<J> {
    let p = geo_host::app::open_project(h, path, None).with_context(|| path.display().to_string())?;
    // The workspace looks at a project the first time it is opened; do the same here, read-only.
    if geo_host::app::last_readiness(h, &p.id)?.is_none() {
        say("Looking at the project first (this only reads it)...");
        let _ = geo_host::app::inspect(h, &p.id, &|_, _, _| {});
    }
    geo_host::trust::view(h, &p.id)
}

pub fn run(home_dir: &Option<PathBuf>, path: &Path, json: bool) -> Result<i32> {
    let h = Home::open(&home_dir.clone().unwrap_or_else(Home::default_dir))?;
    let v = view(&h, path, &|m| {
        if !json {
            eprintln!("{m}");
        }
    })?;
    if json {
        println!("{}", serde_json::to_string_pretty(&v)?);
    } else {
        print!("{}", render(&v, &path.display().to_string()));
    }
    Ok(0)
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn view() -> J {
        json!({
            "project": {"name": "refunds", "root": "/work/refunds"}, "generated_ms": 10_000_000u64,
            "notes": [],
            "agents": [{"name": "agent-py", "tasks": ["refund-one"], "open_problems": 1, "last_checked_ms": 10_000_000u64 - 7_300_000}],
            "actions": [{"plain": "Refund (payments)", "level": {"current": 0, "enforced": false},
                "guard": {"words": "No Guard is set up for payments, so nothing watches or stops this action yet."},
                "next_level": {"level": 1, "ready": false, "conditions": [
                    {"plain": "Guard is watching Refund", "state": "missing", "evidence": "Guard is not set up for this tool."},
                    {"plain": "Guard can be reached", "state": "unknown", "evidence": "Not checked yet."}]}},
                {"plain": "Send mail (mail)", "level": {"current": 1, "enforced": true},
                "guard": {"words": "Guard for mail is stopping calls that break its rules before they are sent."},
                "next_level": null}],
            "gauges": {"assessment": {"words": "The latest check found 1 problem to look at."},
                "integrity": {"words": "No certificate has been issued, so there is no record to check."},
                "applicability": {"words": "No certificate has been issued, so there is nothing to compare with the project."}},
            "situations": {"rows": [{"cells": [{"state": "held"}, {"state": "broke"}, {"state": "untried"}, {"state": "untried"}]}]},
            "next": {"kind": "fix", "label": "Check my fix", "words": "It refunded twice. Change the code, then check your fix.", "link": "project/p-1/problems/f-abc"}
        })
    }

    #[test]
    fn status_reads_in_plain_words_with_the_command_for_the_next_step() {
        let t = render(&view(), "./refunds");
        for want in [
            "refunds  (/work/refunds)",
            "agent-py (tasks: refund-one): 1 open problem, checked 2 h ago",
            "Refund (payments): level 0, Not started",
            "No Guard is set up for payments, so nothing watches or stops this action yet.",
            "[missing]        Guard is watching Refund",
            "Guard is not set up for this tool.",
            "Send mail (mail): level 1, Guard on",
            "Guard for mail is stopping calls that break its rules",
            "Latest check: The latest check found 1 problem to look at.",
            "No certificate yet.",
            "1 held, 1 broke, 2 not tried yet",
            "Next: Check my fix",
            "Command: geo verify f-abc   (after you change the code)",
        ] {
            assert!(t.contains(want), "{want}\n---\n{t}");
        }
        assert!(!t.contains('%') && !t.to_lowercase().contains("safe"), "{t}");
    }

    #[test]
    fn progress_names_what_is_not_met_and_never_counts_unknown_as_met() {
        let mut v = view();
        v["actions"][0]["id"] = json!("payments.refund");
        v["actions"][0]["next_level"]["conditions"]
            .as_array_mut()
            .unwrap()
            .push(json!({"plain": "A met one", "state": "met", "evidence": "Fine."}));
        let p = progress(&v, "./refunds");
        let nl = &p["actions"][0]["next_level"];
        assert_eq!((nl["met"].as_array().unwrap().len(), nl["missing"].as_array().unwrap().len()), (1, 1));
        assert_eq!(nl["unknown"][0]["plain"], "Guard can be reached");
        let t = render_progress(&p);
        for want in [
            "Refund (payments): level 0, Not started; to turn Guard on (1, Guard on): 1 met, 1 missing, 1 not known yet",
            "missing: Guard is watching Refund",
            "not known yet: Guard can be reached",
            "Send mail (mail): level 1, Guard on (nothing more to work toward)",
            "next: Check my fix.",
            "command: geo verify f-abc",
        ] {
            assert!(t.contains(want), "{want}\n---\n{t}");
        }
        assert!(!t.contains('%') && !t.to_lowercase().contains("safe"), "{t}");
        // No effectful action: said, not left blank.
        let none = json!({"actions": [], "next": {"kind": "check", "label": "Check", "words": "w"}});
        let empty = render_progress(&progress(&none, "."));
        assert!(empty.contains("nothing for Guard to watch yet"), "{empty}");
    }

    #[test]
    fn every_next_step_has_a_command() {
        for k in [
            "inspect",
            "answer",
            "check",
            "follow",
            "fix",
            "read_problem",
            "keep",
            "certificate",
            "recheck",
            "shadow",
            "nothing",
        ] {
            let c = command_for(&json!({"kind": k, "link": "project/p-1/problems/f-1"}), ".");
            assert!(c.starts_with("geo "), "{k}: {c}");
        }
    }
}
