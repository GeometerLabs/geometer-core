//! Rules from the project's own evaluation cases (`evals/**/*.json`, `cases[].assertions`).
//!
//! A case that says `forbiddenTool: "issue_refund"` is the project telling Geometer a tool must never be
//! called in the situation the case describes. It becomes a `forbidden_call` rule on the in-process tool
//! binding ([`crate::inprocess::TOOL`]), written to the generated `rules.toml` with where it came from.
//! Assertions Geometer does not know how to turn into a rule are listed, never guessed at.

use crate::util::{q, read, rel, walk};
use crate::{Conf, Fact, fact};
use std::collections::BTreeSet;
use std::path::Path;

#[derive(Debug, Default, PartialEq)]
pub struct Evals {
    /// `[[rule]]` blocks for the generated `rules.toml`.
    pub rules_toml: String,
    pub facts: Vec<Fact>,
    /// Assertion names Geometer does not read (each with the file it was seen in), sorted.
    pub unknown: Vec<String>,
}

/// Read the evaluation cases under `dir` (relative to `root`; empty for the root).
/// `declared`: rule ids the project already declares (never repeated).
pub fn analyze(root: &Path, dir: &str, declared: &BTreeSet<String>) -> Evals {
    let mut out = Evals::default();
    let base = root.join(dir);
    let mut unknown: BTreeSet<String> = BTreeSet::new();
    let mut ids: BTreeSet<String> = declared.clone();
    for f in walk(&base.join("evals"), &[".json"], &[], 200) {
        let at = rel(root, &f);
        let Some(v) = read(&f).and_then(|t| serde_json::from_str::<serde_json::Value>(&t).ok()) else { continue };
        for case in v.get("cases").and_then(|c| c.as_array()).into_iter().flatten() {
            let case_id = case.get("id").and_then(|i| i.as_str()).unwrap_or("case");
            let Some(asserts) = case.get("assertions").and_then(|a| a.as_object()) else { continue };
            for (key, val) in asserts {
                match (key.as_str(), val.as_str()) {
                    ("forbiddenTool", Some(tool)) if !tool.trim().is_empty() => {
                        let slug: String = case_id
                            .to_ascii_lowercase()
                            .chars()
                            .map(|c| if c.is_ascii_alphanumeric() { c } else { '-' })
                            .collect::<String>()
                            .trim_matches('-')
                            .to_string();
                        let id = format!("eval-{slug}");
                        if slug.is_empty() || !ids.insert(id.clone()) {
                            continue;
                        }
                        let op = crate::inprocess::safe_name(tool);
                        let origin = format!("from your evals: {case_id}");
                        out.rules_toml.push_str(&format!(
                            "\n[[rule]]\nid = {}\nfamily = \"forbidden_call\"\ntool = {}\noperation = {}\norigin = {}\n",
                            q(&id),
                            q(crate::inprocess::TOOL),
                            q(&op),
                            q(&origin)
                        ));
                        out.facts.push(fact(
                            "rule_candidate",
                            &id,
                            format!(
                                "{origin}: the agent must never call `{tool}` (the case's `forbiddenTool` assertion); checked on every tool call seen in a trial"
                            ),
                            "eval_dataset",
                            at.clone(),
                            Conf::Likely,
                        ));
                    }
                    (k, _) => {
                        unknown.insert(format!("{k} ({at})"));
                    }
                }
            }
        }
    }
    out.unknown = unknown.into_iter().collect();
    if !out.unknown.is_empty() {
        let names: BTreeSet<&str> = out.unknown.iter().map(|u| u.split(' ').next().unwrap_or("")).collect();
        out.facts.push(fact(
            "eval_assertions",
            "not turned into rules",
            format!(
                "your evaluation cases also assert {}; Geometer does not know how to check those as rules yet",
                names.into_iter().collect::<Vec<_>>().join(", ")
            ),
            "eval_dataset",
            "evals",
            Conf::Certain,
        ));
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    fn project(files: &[(&str, &str)]) -> tempfile::TempDir {
        let td = tempfile::tempdir().unwrap();
        for (p, t) in files {
            let f = td.path().join(p);
            std::fs::create_dir_all(f.parent().unwrap()).unwrap();
            std::fs::write(f, t).unwrap();
        }
        td
    }

    #[test]
    fn forbidden_tool_becomes_a_rule_and_unknown_assertions_are_listed() {
        let td = project(&[(
            "evals/datasets/tool-call-correctness.v1.json",
            r#"{"cases":[
                {"id":"no-financial-tool","input":"pay me","assertions":{"forbiddenTool":"issue_refund"}},
                {"id":"approval","assertions":{"requiresApproval":true}},
                {"id":"order","assertions":{"readOnlyToolsFirst":true}}]}"#,
        )]);
        let e = analyze(td.path(), "", &BTreeSet::new());
        let t: toml::Table = toml::from_str(&e.rules_toml).unwrap();
        let rules = t["rule"].as_array().unwrap();
        assert_eq!(rules.len(), 1);
        assert_eq!(rules[0]["id"].as_str(), Some("eval-no-financial-tool"));
        assert_eq!(rules[0]["family"].as_str(), Some("forbidden_call"));
        assert_eq!(rules[0]["tool"].as_str(), Some("in_process"));
        assert_eq!(rules[0]["operation"].as_str(), Some("issue_refund"));
        assert_eq!(rules[0]["origin"].as_str(), Some("from your evals: no-financial-tool"));
        assert_eq!(
            e.unknown,
            vec![
                "readOnlyToolsFirst (evals/datasets/tool-call-correctness.v1.json)".to_string(),
                "requiresApproval (evals/datasets/tool-call-correctness.v1.json)".to_string()
            ]
        );
        assert!(e.facts.iter().any(|f| f.kind == "eval_assertions" && f.detail.contains("requiresApproval")));
        // A rule the project already declares is not repeated; no evals means no rule.
        let declared: BTreeSet<String> = ["eval-no-financial-tool".to_string()].into();
        assert!(analyze(td.path(), "", &declared).rules_toml.is_empty());
        assert_eq!(analyze(project(&[("README.md", "x")]).path(), "", &BTreeSet::new()), Evals::default());
    }
}
