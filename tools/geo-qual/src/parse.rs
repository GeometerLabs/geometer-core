//! Outcome derivation from raw output. The checker calls the same functions
//! on the stored raw files, so a manifest's recorded outcome is always
//! re-derived rather than trusted.

use crate::model::Derived;
use anyhow::{Result, bail};

pub fn validate_parser(p: &str) -> Result<()> {
    match p {
        "exit" | "cargo-test" | "node-test" | "pytest" | "unittest" | "go-test" => Ok(()),
        _ if p.starts_with("report:") && p.len() > 7 => Ok(()),
        _ => bail!("unknown parser {p}"),
    }
}

fn nums_before(line: &str, word: &str) -> Option<u64> {
    // "... 12 passed; ..." -> 12 for word "passed"
    let idx = line.find(word)?;
    let head = line[..idx].trim_end();
    let digits: String = head.chars().rev().take_while(|c| c.is_ascii_digit()).collect();
    if digits.is_empty() {
        return None;
    }
    digits.chars().rev().collect::<String>().parse().ok()
}

fn finish(exit_ok: bool, passed: u64, failed: u64, detail: String) -> Derived {
    let outcome = if failed > 0 || !exit_ok {
        "fail"
    } else if passed == 0 {
        // A green exit that executed nothing is not a pass (system invariant 4).
        "unexercised"
    } else {
        "pass"
    };
    Derived { outcome: outcome.into(), passed, failed, detail }
}

/// Derive the outcome. `report` is the content of the declared report file
/// for `report:` parsers (None if the producer never wrote it).
pub fn derive(
    parser: &str,
    exit_code: Option<i32>,
    timed_out: bool,
    stdout: &str,
    stderr: &str,
    truncated: bool,
    report: Option<&str>,
) -> Derived {
    if timed_out {
        return Derived { outcome: "error".into(), passed: 0, failed: 0, detail: "timed out".into() };
    }
    if truncated {
        return Derived { outcome: "inconclusive".into(), passed: 0, failed: 0, detail: "output truncated".into() };
    }
    let exit_ok = exit_code == Some(0);
    let all = format!("{stdout}\n{stderr}");
    match parser {
        "exit" => Derived {
            outcome: if exit_ok { "pass" } else { "fail" }.into(),
            passed: exit_ok as u64,
            failed: (!exit_ok) as u64,
            detail: format!("exit {exit_code:?}"),
        },
        "cargo-test" => {
            let (mut p, mut f) = (0, 0);
            for l in all.lines().filter(|l| l.starts_with("test result:")) {
                p += nums_before(l, " passed").unwrap_or(0);
                f += nums_before(l, " failed").unwrap_or(0);
            }
            finish(exit_ok, p, f, String::new())
        }
        "node-test" => {
            let (mut p, mut f) = (0, 0);
            for l in all.lines() {
                let t = l.trim_start_matches(['#', ' ', 'ℹ']).trim();
                if let Some(n) = t.strip_prefix("pass ") {
                    p += n.trim().parse().unwrap_or(0);
                }
                if let Some(n) = t.strip_prefix("fail ") {
                    f += n.trim().parse().unwrap_or(0);
                }
            }
            finish(exit_ok, p, f, String::new())
        }
        "pytest" => {
            // Summary line, e.g. "==== 3 passed, 1 failed in 0.1s ====".
            let line =
                all.lines().rev().find(|l| l.contains(" passed") || l.contains(" failed") || l.contains(" error"));
            let (p, f) = line.map_or((0, 0), |l| {
                (
                    nums_before(l, " passed").unwrap_or(0),
                    nums_before(l, " failed").unwrap_or(0) + nums_before(l, " error").unwrap_or(0),
                )
            });
            finish(exit_ok, p, f, String::new())
        }
        "unittest" => {
            // "Ran 12 tests in 0.1s" then "OK" or "FAILED (failures=1, errors=2)".
            let ran = all
                .lines()
                .filter_map(|l| l.strip_prefix("Ran "))
                .filter_map(|r| r.split_whitespace().next()?.parse::<u64>().ok())
                .sum::<u64>();
            let mut f = 0;
            for l in all.lines().filter(|l| l.starts_with("FAILED (")) {
                for part in l.trim_start_matches("FAILED (").trim_end_matches(')').split(", ") {
                    if let Some((k, v)) = part.split_once('=')
                        && (k == "failures" || k == "errors")
                    {
                        f += v.parse::<u64>().unwrap_or(1);
                    }
                }
            }
            finish(exit_ok, ran.saturating_sub(f), f, String::new())
        }
        "go-test" => {
            let p = all.lines().filter(|l| l.trim_start().starts_with("--- PASS")).count() as u64;
            let f = all.lines().filter(|l| l.trim_start().starts_with("--- FAIL")).count() as u64;
            finish(exit_ok, p, f, String::new())
        }
        _ => {
            // report:<path>: {"cases":[{"id":..,"outcome":"pass"|"fail"|...}]}
            let Some(text) = report else {
                return Derived {
                    outcome: "error".into(),
                    passed: 0,
                    failed: 0,
                    detail: "report file not produced".into(),
                };
            };
            let v: serde_json::Value = match serde_json::from_str(text) {
                Ok(v) => v,
                Err(e) => {
                    return Derived {
                        outcome: "error".into(),
                        passed: 0,
                        failed: 0,
                        detail: format!("report unparsable: {e}"),
                    };
                }
            };
            let cases = v.get("cases").and_then(|c| c.as_array()).cloned().unwrap_or_default();
            let (mut p, mut f) = (0, 0);
            let mut bad = Vec::new();
            for c in &cases {
                match c.get("outcome").and_then(|o| o.as_str()) {
                    Some("pass") => p += 1,
                    other => {
                        f += 1;
                        bad.push(format!(
                            "{}={}",
                            c.get("id").and_then(|i| i.as_str()).unwrap_or("?"),
                            other.unwrap_or("missing")
                        ));
                    }
                }
            }
            finish(exit_ok, p, f, bad.join(", "))
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn cargo_zero_tests_is_unexercised_not_pass() {
        let d = derive("cargo-test", Some(0), false, "test result: ok. 0 passed; 0 failed; 0 ignored", "", false, None);
        assert_eq!(d.outcome, "unexercised");
    }

    #[test]
    fn cargo_sums_and_failures() {
        let out = "test result: ok. 3 passed; 0 failed; 0 ignored\ntest result: FAILED. 2 passed; 1 failed; 0 ignored";
        let d = derive("cargo-test", Some(101), false, out, "", false, None);
        assert_eq!((d.outcome.as_str(), d.passed, d.failed), ("fail", 5, 1));
    }

    #[test]
    fn green_exit_with_failures_in_log_still_fails() {
        let d = derive("pytest", Some(0), false, "=== 2 passed, 1 failed in 0.2s ===", "", false, None);
        assert_eq!(d.outcome, "fail");
    }

    #[test]
    fn report_without_file_is_error_and_bad_case_fails() {
        assert_eq!(derive("report:r.json", Some(0), false, "", "", false, None).outcome, "error");
        let r = r#"{"cases":[{"id":"a","outcome":"pass"},{"id":"b","outcome":"unknown"}]}"#;
        let d = derive("report:r.json", Some(0), false, "", "", false, Some(r));
        assert_eq!((d.outcome.as_str(), d.detail.as_str()), ("fail", "b=unknown"));
    }

    #[test]
    fn unittest_counts() {
        let d =
            derive("unittest", Some(1), false, "", "Ran 5 tests in 0.1s\n\nFAILED (failures=1, errors=1)", false, None);
        assert_eq!((d.outcome.as_str(), d.passed, d.failed), ("fail", 3, 2));
        let d = derive("unittest", Some(0), false, "", "Ran 3 tests in 0.0s\n\nOK", false, None);
        assert_eq!((d.outcome.as_str(), d.passed), ("pass", 3));
    }

    #[test]
    fn timeout_and_truncation_never_pass() {
        assert_eq!(derive("exit", Some(0), true, "", "", false, None).outcome, "error");
        assert_eq!(derive("exit", Some(0), false, "", "", true, None).outcome, "inconclusive");
    }
}
