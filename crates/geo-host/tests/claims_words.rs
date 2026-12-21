//! The claims rules for text a person reads: no "safe", "safer", "safety", "safely", "proves",
//! "proven", "guarantee(s/d)", "certified" or "compliant", and none of the phrases "zero-config",
//! "any agent", "every framework" or "battle-tested", in a string literal of the host, the CLI
//! or the Guard service, or in the prose of the user docs (docs/user). Test modules, comments and code identifiers are
//! skipped; "unsafe" is a different word.

use std::path::{Path, PathBuf};

const BANNED: &[&str] = &[
    "safe",
    "safer",
    "safety",
    "safely",
    "proves",
    "proven",
    "guarantee",
    "guarantees",
    "guaranteed",
    "certified",
    "compliant",
];

/// Phrases, matched on the text with its hyphens and spaces made one space (so "zero config" and
/// "battle tested" count too).
const BANNED_PHRASES: &[&str] = &["zero config", "any agent", "every framework", "battle tested"];

fn banned_phrase(text: &str) -> Option<String> {
    let flat: String = text
        .to_lowercase()
        .chars()
        .map(|c| if c.is_alphanumeric() { c } else { ' ' })
        .collect::<String>()
        .split_whitespace()
        .collect::<Vec<_>>()
        .join(" ");
    let padded = format!(" {flat} ");
    BANNED_PHRASES.iter().find(|p| padded.contains(&format!(" {p} "))).map(|p| p.to_string())
}

fn rs_files(dir: &Path, out: &mut Vec<PathBuf>) {
    for e in std::fs::read_dir(dir).unwrap().flatten() {
        let p = e.path();
        if p.is_dir() {
            rs_files(&p, out);
        } else if p.extension().is_some_and(|x| x == "rs") {
            out.push(p);
        }
    }
}

/// The string literals of production code on one line (escape-aware; raw strings are rare in messages).
fn literals(line: &str) -> Vec<String> {
    let (mut out, mut cur, mut inside, mut esc) = (vec![], String::new(), false, false);
    for c in line.chars() {
        if inside {
            if esc {
                esc = false;
                cur.push(c);
            } else if c == '\\' {
                esc = true;
            } else if c == '"' {
                inside = false;
                out.push(std::mem::take(&mut cur));
            } else {
                cur.push(c);
            }
        } else if c == '"' {
            inside = true;
        }
    }
    if inside {
        out.push(cur);
    }
    out
}

fn banned_in(text: &str) -> Option<String> {
    // Format placeholders such as {safe} are code, not words.
    let (mut plain, mut depth) = (String::new(), 0);
    for c in text.chars() {
        match c {
            '{' => depth += 1,
            '}' if depth > 0 => depth -= 1,
            _ if depth == 0 => plain.push(c),
            _ => {}
        }
    }
    let lower = plain.to_lowercase();
    lower
        .split(|c: char| !(c.is_alphanumeric() || c == '_'))
        .find(|w| BANNED.contains(w))
        .map(String::from)
        .or_else(|| banned_phrase(&plain))
}

#[test]
fn phrases_are_found_however_they_are_written() {
    for t in [
        "Zero-config setup",
        "zero config",
        "works with ANY agent",
        "every framework",
        "battle-tested",
        "Battle tested.",
    ] {
        assert!(banned_in(t).is_some(), "{t}");
    }
    for t in ["zero configuration needed", "many agents", "each framework", "tested in battle", "company agent"] {
        assert!(banned_phrase(t).is_none(), "{t}");
    }
}

/// The prose of a user docs page: fenced code blocks and inline code are not prose.
fn prose_of(md: &str) -> Vec<(usize, String)> {
    let mut out = vec![];
    let mut fenced = false;
    for (i, line) in md.lines().enumerate() {
        if line.trim_start().starts_with("```") {
            fenced = !fenced;
            continue;
        }
        if fenced {
            continue;
        }
        let mut prose = String::new();
        for (j, part) in line.split('`').enumerate() {
            if j % 2 == 0 {
                prose.push_str(part);
                prose.push(' ');
            }
        }
        out.push((i + 1, prose));
    }
    out
}

#[test]
fn no_banned_word_in_the_user_docs() {
    let dir = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../docs/user");
    let mut pages: Vec<PathBuf> = std::fs::read_dir(&dir)
        .unwrap()
        .flatten()
        .map(|e| e.path())
        .filter(|p| p.extension().is_some_and(|x| x == "md"))
        // The writers' guide, not a published page: it names the words in order to ban them.
        .filter(|p| p.file_name().is_some_and(|n| n != "README.md"))
        .collect();
    pages.sort();
    assert!(pages.len() > 20, "found only {} pages", pages.len());
    let mut bad = vec![];
    for p in pages {
        for (n, prose) in prose_of(&std::fs::read_to_string(&p).unwrap()) {
            if let Some(w) = banned_in(&prose) {
                bad.push(format!("{}:{n}: {w}: {}", p.file_name().unwrap().to_string_lossy(), prose.trim()));
            }
        }
    }
    assert!(bad.is_empty(), "banned words in the user docs:\n{}", bad.join("\n"));
}

#[test]
fn no_banned_word_in_user_facing_strings() {
    let root = Path::new(env!("CARGO_MANIFEST_DIR")).join("../..");
    let mut files = vec![];
    for d in [
        "crates/geo-host/src",
        "apps/cli/src",
        "adapters/boundaries/guard/src",
        "crates/geo-verify/src",
        "crates/geo-evidence/src",
    ] {
        rs_files(&root.join(d), &mut files);
    }
    assert!(files.len() > 50, "found only {} source files", files.len());
    let mut bad = vec![];
    for f in files {
        let text = std::fs::read_to_string(&f).unwrap();
        // Everything from the first test module on is test code.
        let prod = text.split("#[cfg(test)]").next().unwrap();
        for (i, line) in prod.lines().enumerate() {
            let t = line.trim_start();
            // `///` doc comments in the CLI become its --help text, so they are user-facing there.
            let cli_help = t.starts_with("///") && f.starts_with(root.join("apps/cli"));
            let text_line = if cli_help {
                format!("\"{}\"", t.trim_start_matches('/').replace('"', "'"))
            } else {
                line.to_string()
            };
            if (t.starts_with("//") && !cli_help)
                || t.starts_with("assert")
                || t.starts_with("unreachable!")
                || t.starts_with("for bad ")
                || t.contains("FORBIDDEN")
            {
                continue;
            }
            for lit in literals(&text_line) {
                if let Some(w) = banned_in(&lit) {
                    bad.push(format!(
                        "{}:{}: {w}: {}",
                        f.strip_prefix(&root).unwrap().display(),
                        i + 1,
                        lit.chars().take(100).collect::<String>()
                    ));
                }
            }
        }
    }
    assert!(bad.is_empty(), "banned words in user-facing strings:\n{}", bad.join("\n"));
}
