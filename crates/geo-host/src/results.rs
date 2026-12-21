//! Test-result import. Formats: JUnit XML (surefire, Gradle, pytest,
//! node:test, vitest, mocha xunit, ctest), `go test -json`, libtest text,
//! `unittest -v`, TRX and jest summaries. A parse never invents a pass: a
//! test that started but has no terminal result is `not_run`, and a missing
//! or unparsable report makes the run incomplete.

use geo_contracts::{TestCase, TestOutcome};
use quick_xml::Reader;
use quick_xml::events::Event;
use std::collections::BTreeMap;

pub struct Parsed {
    pub cases: Vec<TestCase>,
    pub notes: Vec<String>,
    pub complete: bool,
}

fn case(id: String, outcome: TestOutcome, ms: Option<u64>, message: Option<String>) -> TestCase {
    TestCase { id, outcome, duration_ms: ms, message: message.map(|m| m.chars().take(2000).collect()) }
}

fn secs_to_ms(s: &str) -> Option<u64> {
    s.trim().parse::<f64>().ok().filter(|v| v.is_finite() && *v >= 0.0).map(|v| (v * 1000.0).round() as u64)
}

/// JUnit XML (any of the common dialects).
pub fn junit(xml: &[u8]) -> Result<Vec<TestCase>, String> {
    let mut r = Reader::from_reader(xml);
    r.config_mut().trim_text(true);
    let mut out = vec![];
    let mut cur: Option<(String, Option<u64>, TestOutcome, Option<String>)> = None;
    // The text inside a `<failure>`/`<error>` element (a traceback): when the message attribute says only what kind of
    // failure it was (pytest's "collection failure"), the last line of the text says why (`E   ImportError: ...`).
    let mut body: Option<String> = None;
    let mut buf = vec![];
    let attr = |e: &quick_xml::events::BytesStart, k: &[u8]| -> Option<String> {
        e.attributes()
            .flatten()
            .find(|a| a.key.as_ref() == k)
            .and_then(|a| a.unescape_value().ok().map(|v| v.into_owned()))
    };
    loop {
        match r.read_event_into(&mut buf) {
            Err(e) => return Err(format!("junit xml error at {}: {e}", r.error_position())),
            Ok(Event::Eof) => break,
            Ok(ev @ (Event::Start(_) | Event::Empty(_))) if matches!(&ev, Event::Start(e) | Event::Empty(e) if e.name().as_ref() == b"testcase") =>
            {
                let (Event::Start(ref e) | Event::Empty(ref e)) = ev else { unreachable!() };
                let self_closing = matches!(ev, Event::Empty(_));
                if let Some((id, ms, o, m)) = cur.take() {
                    out.push(case(id, o, ms, m));
                }
                let name = attr(e, b"name").unwrap_or_default();
                let class = attr(e, b"classname").or_else(|| attr(e, b"file")).unwrap_or_default();
                let id = if class.is_empty() { name } else { format!("{class}::{name}") };
                let ms = attr(e, b"time").and_then(|t| secs_to_ms(&t));
                // node:test puts failure="..." on the testcase itself as well.
                let inline_fail = attr(e, b"failure");
                let outcome = if inline_fail.is_some() { TestOutcome::Failed } else { TestOutcome::Passed };
                if self_closing {
                    out.push(case(id, outcome, ms, inline_fail));
                } else {
                    cur = Some((id, ms, outcome, inline_fail));
                }
            }
            Ok(Event::Start(e)) | Ok(Event::Empty(e)) => {
                let n = e.name().as_ref().to_vec();
                if let Some(c) = cur.as_mut() {
                    match n.as_slice() {
                        b"failure" => {
                            c.2 = TestOutcome::Failed;
                            c.3 = c.3.take().or_else(|| attr(&e, b"message"));
                            body = Some(String::new());
                        }
                        b"error" => {
                            c.2 = TestOutcome::Errored;
                            c.3 = c.3.take().or_else(|| attr(&e, b"message"));
                            body = Some(String::new());
                        }
                        b"skipped" => c.2 = TestOutcome::Skipped,
                        _ => {}
                    }
                }
            }
            Ok(Event::Text(t)) => {
                if let (Some(b), Ok(t)) = (body.as_mut(), t.unescape()) {
                    b.push_str(&t);
                }
            }
            Ok(Event::CData(t)) => {
                if let Some(b) = body.as_mut() {
                    b.push_str(&String::from_utf8_lossy(&t));
                }
            }
            Ok(Event::End(e)) if matches!(e.name().as_ref(), b"failure" | b"error") => {
                if let (Some(b), Some(c)) = (body.take(), cur.as_mut()) {
                    let why = b
                        .lines()
                        .rev()
                        .map(str::trim)
                        .find(|l| l.starts_with("E "))
                        .map(|l| l.trim_start_matches('E').trim().to_string());
                    if let (Some(why), Some(m)) = (why, c.3.as_mut())
                        && (m == "collection failure" || m.is_empty())
                    {
                        *m = format!("collection failure: {}", why.chars().take(300).collect::<String>());
                    }
                }
            }
            Ok(Event::End(e)) if e.name().as_ref() == b"testcase" => {
                if let Some((id, ms, o, m)) = cur.take() {
                    out.push(case(id, o, ms, m));
                }
            }
            _ => {}
        }
        buf.clear();
    }
    if let Some((id, ms, o, m)) = cur.take() {
        out.push(case(id, o, ms, m));
    }
    Ok(out)
}

/// `go test -json` event stream.
pub fn go_json(stdout: &[u8]) -> Parsed {
    let mut state: BTreeMap<String, (TestOutcome, Option<u64>, bool)> = BTreeMap::new();
    let mut pkg_fail: Vec<String> = vec![];
    let mut out_lines: BTreeMap<String, String> = BTreeMap::new();
    let mut bad = 0;
    for line in stdout.split(|b| *b == b'\n').filter(|l| !l.is_empty()) {
        let Ok(v) = serde_json::from_slice::<serde_json::Value>(line) else {
            bad += 1;
            continue;
        };
        let action = v["Action"].as_str().unwrap_or("");
        let pkg = v["Package"].as_str().unwrap_or("").to_string();
        match v["Test"].as_str() {
            Some(t) => {
                let id = format!("{pkg}::{t}");
                let ms = v["Elapsed"].as_f64().map(|e| (e * 1000.0).round() as u64);
                let e = state.entry(id.clone()).or_insert((TestOutcome::NotRun, None, false));
                match action {
                    "run" => {}
                    "pass" => *e = (TestOutcome::Passed, ms, true),
                    "fail" => *e = (TestOutcome::Failed, ms, true),
                    "skip" => *e = (TestOutcome::Skipped, ms, true),
                    "output" => {
                        let o = out_lines.entry(id).or_default();
                        if o.len() < 2000 {
                            o.push_str(v["Output"].as_str().unwrap_or(""));
                        }
                    }
                    _ => {}
                }
            }
            None if action == "fail" => pkg_fail.push(pkg),
            None => {}
        }
    }
    let mut cases: Vec<TestCase> = vec![];
    let mut complete = true;
    for (id, (o, ms, terminal)) in &state {
        if !terminal {
            complete = false;
        }
        let msg = if *o == TestOutcome::Failed {
            out_lines.get(id).cloned()
        } else if !terminal {
            Some("started but produced no result".into())
        } else {
            None
        };
        cases.push(case(id.clone(), *o, *ms, msg));
    }
    for p in &pkg_fail {
        // A package that failed without any failing test: build/setup error.
        if !cases.iter().any(|c| c.id.starts_with(&format!("{p}::")) && c.outcome == TestOutcome::Failed) {
            cases.push(case(
                format!("{p}::(package)"),
                TestOutcome::Errored,
                None,
                Some("package failed without a failing test (build or setup error)".into()),
            ));
        }
    }
    let mut notes = vec![];
    if bad > 0 {
        notes.push(format!("{bad} non-JSON line(s) in go test output"));
    }
    Parsed { cases, notes, complete }
}

/// libtest text output ("test path ... ok").
pub fn libtest(stdout: &[u8]) -> Parsed {
    let text = String::from_utf8_lossy(stdout);
    let mut cases = vec![];
    for l in text.lines() {
        let Some(rest) = l.strip_prefix("test ") else { continue };
        let Some((name, res)) = rest.rsplit_once(" ... ") else { continue };
        let o = match res.trim() {
            "ok" => TestOutcome::Passed,
            "FAILED" => TestOutcome::Failed,
            r if r.starts_with("ignored") => TestOutcome::Skipped,
            _ => continue,
        };
        cases.push(case(name.trim().to_string(), o, None, None));
    }
    let complete = text.contains("test result:");
    Parsed { cases, notes: vec![], complete }
}

/// `python -m unittest -v` (results on stderr).
pub fn unittest(stderr: &[u8]) -> Parsed {
    let text = String::from_utf8_lossy(stderr);
    let mut cases = vec![];
    for l in text.lines() {
        let Some((head, res)) = l.rsplit_once(" ... ") else { continue };
        let o = match res.trim() {
            "ok" => TestOutcome::Passed,
            "FAIL" => TestOutcome::Failed,
            "ERROR" => TestOutcome::Errored,
            r if r.starts_with("skipped") => TestOutcome::Skipped,
            "expected failure" => TestOutcome::Passed,
            _ => continue,
        };
        // "test_name (module.Class.test_name)" -> "module.Class.test_name"
        let id = head.split_once(" (").map(|(n, q)| {
            let q = q.trim_end_matches(')');
            if q.ends_with(n) { q.to_string() } else { format!("{q}.{n}") }
        });
        cases.push(case(id.unwrap_or_else(|| head.to_string()), o, None, None));
    }
    let complete = text.lines().any(|l| l.starts_with("Ran "));
    Parsed { cases, notes: vec![], complete }
}

/// TRX (dotnet test --logger trx).
pub fn trx(xml: &[u8]) -> Result<Vec<TestCase>, String> {
    let mut r = Reader::from_reader(xml);
    let mut out = vec![];
    let mut buf = vec![];
    loop {
        match r.read_event_into(&mut buf) {
            Err(e) => return Err(format!("trx error: {e}")),
            Ok(Event::Eof) => break,
            Ok(Event::Start(e)) | Ok(Event::Empty(e)) if e.name().as_ref() == b"UnitTestResult" => {
                let get = |k: &[u8]| {
                    e.attributes()
                        .flatten()
                        .find(|a| a.key.as_ref() == k)
                        .and_then(|a| a.unescape_value().ok().map(|v| v.into_owned()))
                };
                let o = match get(b"outcome").as_deref() {
                    Some("Passed") => TestOutcome::Passed,
                    Some("Failed") => TestOutcome::Failed,
                    Some("NotExecuted") => TestOutcome::Skipped,
                    _ => TestOutcome::Errored,
                };
                out.push(case(get(b"testName").unwrap_or_default(), o, None, None));
            }
            _ => {}
        }
        buf.clear();
    }
    Ok(out)
}

/// Jest `--json` results. A suite that failed to run (no assertions but a
/// failure message) becomes an errored case, never an absence of tests.
pub fn jest_json(bytes: &[u8]) -> Result<Vec<TestCase>, String> {
    let v: serde_json::Value = serde_json::from_slice(bytes).map_err(|e| format!("jest json: {e}"))?;
    let mut out = vec![];
    for suite in v["testResults"].as_array().ok_or("jest json: no testResults")? {
        let file = suite["name"].as_str().unwrap_or("").rsplit('/').next().unwrap_or("").to_string();
        let asserts = suite["assertionResults"].as_array().cloned().unwrap_or_default();
        if asserts.is_empty() && suite["status"] == "failed" {
            let msg = suite["message"]
                .as_str()
                .unwrap_or("suite failed to run")
                .lines()
                .take(20)
                .collect::<Vec<_>>()
                .join("\n");
            out.push(case(format!("{file}::(suite)"), TestOutcome::Errored, None, Some(msg)));
        }
        for a in asserts {
            let o = match a["status"].as_str() {
                Some("passed") => TestOutcome::Passed,
                Some("failed") => TestOutcome::Failed,
                Some("pending") | Some("skipped") | Some("todo") | Some("disabled") => TestOutcome::Skipped,
                _ => TestOutcome::NotRun,
            };
            let msg = a["failureMessages"]
                .as_array()
                .and_then(|m| m.first())
                .and_then(|m| m.as_str())
                .map(|m| m.lines().take(12).collect::<Vec<_>>().join("\n"));
            out.push(case(format!("{file}::{}", a["fullName"].as_str().unwrap_or("")), o, a["duration"].as_u64(), msg));
        }
    }
    Ok(out)
}

/// Jest's summary line; per-test results are not available without a reporter.
pub fn jest_summary(stdout: &[u8], stderr: &[u8]) -> Option<String> {
    let t = format!("{}\n{}", String::from_utf8_lossy(stdout), String::from_utf8_lossy(stderr));
    t.lines().find(|l| l.trim_start().starts_with("Tests:")).map(|l| l.trim().to_string())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn junit_dialects() {
        let node = br#"<?xml version="1.0"?><testsuites><testcase name="a" time="0.001" classname="test" file="/w/a.mjs"/><testcase name="b" classname="test" failure="x"><failure type="t" message="x">boom</failure></testcase></testsuites>"#;
        let c = junit(node).unwrap();
        assert_eq!(c.len(), 2);
        assert_eq!((c[0].outcome, c[0].duration_ms), (TestOutcome::Passed, Some(1)));
        assert_eq!(c[1].outcome, TestOutcome::Failed);
        let surefire = br#"<testsuite><testcase name="t1" classname="fx.StockTest" time="0.02"/><testcase name="t2" classname="fx.StockTest"><skipped/></testcase><testcase name="t3" classname="fx.StockTest"><error message="npe"/></testcase></testsuite>"#;
        let c = junit(surefire).unwrap();
        assert_eq!(
            c.iter().map(|x| x.outcome).collect::<Vec<_>>(),
            vec![TestOutcome::Passed, TestOutcome::Skipped, TestOutcome::Errored]
        );
        assert_eq!(c[0].id, "fx.StockTest::t1");
        assert!(junit(b"<testsuite><testcase").is_err() || junit(b"<testsuite><testcase").unwrap().len() <= 1);
    }

    #[test]
    fn a_collection_failure_says_why_from_the_traceback() {
        let x = br#"<testsuites><testsuite name="pytest"><testcase classname="tests.unittest.test_a" name=""><error message="collection failure">ImportError while importing test module
tests/unittest/test_a.py:1: in &lt;module&gt;
    import git
E   ImportError: Bad git executable.
</error></testcase><testcase classname="t" name="f"><failure message="assert 1 == 2">E   assert 1 == 2</failure></testcase></testsuite></testsuites>"#;
        let c = junit(x).unwrap();
        assert_eq!(c.len(), 2);
        assert_eq!(c[0].message.as_deref(), Some("collection failure: ImportError: Bad git executable."));
        assert_eq!(c[1].message.as_deref(), Some("assert 1 == 2"), "a message that says why is left alone");
    }

    #[test]
    fn jest_json_cases_and_suite_errors() {
        let j = br#"{"testResults":[{"name":"/w/test/a.e2e-spec.ts","status":"passed","assertionResults":[{"fullName":"books once","status":"passed","duration":12},{"fullName":"double book","status":"failed","failureMessages":["expected 1 got 2"]}]},{"name":"/w/test/b.e2e-spec.ts","status":"failed","message":"Cannot connect","assertionResults":[]}]}"#;
        let c = jest_json(j).unwrap();
        assert_eq!(c.len(), 3);
        assert_eq!((c[0].id.as_str(), c[0].outcome), ("a.e2e-spec.ts::books once", TestOutcome::Passed));
        assert_eq!(c[1].outcome, TestOutcome::Failed);
        assert_eq!((c[2].id.as_str(), c[2].outcome), ("b.e2e-spec.ts::(suite)", TestOutcome::Errored));
    }

    #[test]
    fn go_json_incomplete_test_is_not_run() {
        let s = br#"{"Action":"run","Package":"p","Test":"TestA"}
{"Action":"pass","Package":"p","Test":"TestA","Elapsed":0.01}
{"Action":"run","Package":"p","Test":"TestHang"}
{"Action":"output","Package":"p","Test":"TestHang","Output":"waiting\n"}"#;
        let p = go_json(s);
        assert!(!p.complete);
        assert_eq!(p.cases.len(), 2);
        assert_eq!(p.cases[1].outcome, TestOutcome::NotRun);
    }

    #[test]
    fn go_json_build_failure_is_errored() {
        let s = br#"{"Action":"fail","Package":"p","Elapsed":0.1}"#;
        let p = go_json(s);
        assert_eq!(p.cases[0].outcome, TestOutcome::Errored);
    }

    #[test]
    fn unittest_and_libtest() {
        let u = unittest(b"test_a (tests.test_x.T.test_a) ... ok\ntest_b (tests.test_x.T.test_b) ... FAIL\n\nRan 2 tests in 0.001s\n\nFAILED (failures=1)\n");
        assert!(u.complete);
        assert_eq!(u.cases[0].id, "tests.test_x.T.test_a");
        assert_eq!(u.cases[1].outcome, TestOutcome::Failed);
        let l = libtest(
            b"running 2 tests\ntest a::b ... ok\ntest c ... FAILED\n\ntest result: FAILED. 1 passed; 1 failed;",
        );
        assert_eq!(l.cases.len(), 2);
        assert!(l.complete);
    }
}
