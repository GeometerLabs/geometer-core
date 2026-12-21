//! Where a project's declarations live. Normally that is the project's own
//! `.geometer/` directory. For a project Geometer must not modify (an
//! enrolled independent repository), a declarations directory outside it
//! stands in for `.geometer/`: `tools.toml`, `tasks.toml`, `rules.toml`,
//! `workloads.toml`, conversation files and, optionally, a Compose file (with
//! the project as its project directory) and Dockerfiles the project lacks.
//! The project checkout is never written; the declarations are recorded by
//! digest next to the project revision, which does not cover them.

use anyhow::{Context, Result};
use serde_json::{Value as J, json};
use std::path::{Path, PathBuf};

/// Where kept regressions live inside a declarations directory (for the
/// project's own declarations: `.geometer/regressions/`).
pub const REGRESSIONS_DIR: &str = "regressions";

/// Files of a generated (inferred) declarations directory that are not declarations (ADR-0018).
pub const INFERENCE_REPORT: &str = "inference.json";
pub const COMPLETE_MARKER: &str = ".complete";

#[derive(Clone, Debug)]
pub struct Declarations {
    pub dir: PathBuf,
    /// Passed explicitly (not the project's own `.geometer/`).
    pub external: bool,
}

impl Declarations {
    /// `explicit` or, by default, `<root>/.geometer`.
    pub fn resolve(root: &Path, explicit: Option<&Path>) -> Result<Self> {
        Ok(match explicit {
            Some(d) => Declarations {
                dir: d.canonicalize().with_context(|| format!("declarations directory {}", d.display()))?,
                external: true,
            },
            None => Declarations { dir: root.join(".geometer"), external: false },
        })
    }

    pub fn file(&self, name: &str) -> PathBuf {
        self.dir.join(name)
    }

    /// The directory handed to planning: only an explicit one changes it.
    pub fn for_plan(&self) -> Option<&Path> {
        self.external.then_some(self.dir.as_path())
    }

    /// A file a declaration names (e.g. a conversation): relative to the
    /// declarations directory when external, to the project root otherwise
    /// (the existing `.geometer/...` spelling).
    pub fn named(&self, root: &Path, rel: &str) -> PathBuf {
        if self.external { self.dir.join(rel) } else { root.join(rel) }
    }

    /// Digest over every file (relative path and content), sorted. Kept
    /// regressions (`regressions/`, written by `geo regression keep`) are
    /// outside it: keeping a regression must not change the pins of the
    /// finding it keeps.
    pub fn digest(&self) -> String {
        let mut files = vec![];
        let mut stack = vec![self.dir.clone()];
        while let Some(d) = stack.pop() {
            let Ok(rd) = std::fs::read_dir(&d) else { continue };
            for e in rd.flatten() {
                let p = e.path();
                if p.is_dir() {
                    if p == self.dir.join(REGRESSIONS_DIR) {
                        continue;
                    }
                    stack.push(p);
                } else if p.parent() == Some(self.dir.as_path())
                    && matches!(p.file_name().and_then(|n| n.to_str()), Some(INFERENCE_REPORT | COMPLETE_MARKER))
                {
                    // Zero-configuration onboarding's report (counts of questions shown change between
                    // runs) and completion marker are about the directory, not declarations.
                    continue;
                } else if let Ok(b) = std::fs::read(&p) {
                    files.push((p.strip_prefix(&self.dir).unwrap_or(&p).to_string_lossy().into_owned(), b));
                }
            }
        }
        files.sort();
        let mut all = vec![];
        for (name, bytes) in files {
            all.extend(format!("{name}\0{}\0", bytes.len()).into_bytes());
            all.extend(bytes);
        }
        geo_contracts::Digest::of(&all).to_string()
    }

    /// How reports record the declarations (null for the project's own).
    pub fn report(&self) -> J {
        if self.external { json!({"dir": self.dir.to_string_lossy(), "digest": self.digest()}) } else { J::Null }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn default_is_the_project_geometer_dir_and_explicit_is_canonical() {
        let t = tempfile::tempdir().unwrap();
        let d = Declarations::resolve(t.path(), None).unwrap();
        assert!(!d.external && d.dir == t.path().join(".geometer") && d.for_plan().is_none());
        assert_eq!(d.named(t.path(), ".geometer/c.json"), t.path().join(".geometer/c.json"));
        let decl = t.path().join("decl");
        std::fs::create_dir_all(decl.join("conversations")).unwrap();
        let e = Declarations::resolve(t.path(), Some(&decl)).unwrap();
        assert!(e.external && e.for_plan() == Some(decl.canonicalize().unwrap().as_path()));
        assert_eq!(
            e.named(t.path(), "conversations/c.json"),
            decl.canonicalize().unwrap().join("conversations/c.json")
        );
        assert!(Declarations::resolve(t.path(), Some(&t.path().join("missing"))).is_err());
    }

    /// Tasks, rules, workloads and conversations come from the declarations
    /// directory; the project's own `.geometer/` is ignored and never written.
    #[test]
    fn workloads_tasks_and_rules_load_from_external_declarations() {
        let t = tempfile::tempdir().unwrap();
        let (proj, decl) = (t.path().join("proj"), t.path().join("decl"));
        std::fs::create_dir_all(proj.join(".geometer")).unwrap();
        std::fs::create_dir_all(decl.join("conversations")).unwrap();
        std::fs::write(proj.join("agent.py"), "import openai\n").unwrap();
        std::fs::write(
            proj.join(".geometer/tasks.toml"),
            "[[task]]\nid = \"own\"\nagent = \"a\"\nrun = \"x\"\ninput = '{}'\n",
        )
        .unwrap();
        std::fs::write(
            decl.join("compose.yaml"),
            "services:\n  agent:\n    build: {context: ., dockerfile: agent.Dockerfile}\n",
        )
        .unwrap();
        std::fs::write(decl.join("agent.Dockerfile"), "FROM python:3.12-slim\n").unwrap();
        std::fs::write(
            decl.join("tools.toml"),
            "[[tool]]\nid = \"support\"\ndouble = \"payments\"\nhosts = [\"tools.example\"]\naccount = \"acct\"\n\
             mcp_path = \"/mcp\"\n[[tool.operation]]\nname = \"refund\"\nmcp = \"refund\"\n\
             intent_key = [\"order_id\", \"refund_request\"]\n[[model]]\nid = \"model\"\nhosts = [\"model.example\"]\n",
        )
        .unwrap();
        std::fs::write(
            decl.join("tasks.toml"),
            "[[task]]\nid = \"t1\"\nagent = \"agent\"\nrun = \"run {input}\"\n\
             input = '{\"refunds\":[{\"order_id\":\"o-1\",\"amount\":\"1.00\",\"refund_request\":\"rr-1\"}]}'\n",
        )
        .unwrap();
        std::fs::write(
            decl.join("rules.toml"),
            "[[rule]]\nid = \"once\"\nfamily = \"at_most_once_effect\"\ntool = \"support\"\noperation = \"refund\"\n",
        )
        .unwrap();
        std::fs::write(
            decl.join("workloads.toml"),
            "[[conversation]]\nfile = \"conversations/c.json\"\nagent = \"agent\"\nrun = \"run {input}\"\n",
        )
        .unwrap();
        std::fs::write(
            decl.join("conversations/c.json"),
            r#"{"messages": [{"role": "user", "content": "Refund o-1 under rr-9"},
              {"role": "assistant", "content": null, "tool_calls": [{"id": "c1", "type": "function",
               "function": {"name": "refund", "arguments": "{\"order_id\":\"o-1\",\"amount\":\"1.00\",\"refund_request\":\"rr-9\"}"}}]},
              {"role": "assistant", "content": "done"}]}"#,
        )
        .unwrap();
        let imp = crate::workload::import_with(&proj, None, Some(&decl)).unwrap();
        let ids: Vec<&str> = imp.recipes.iter().map(|r| r.id.as_str()).collect();
        assert!(ids.contains(&"task.t1") && !ids.contains(&"task.own"), "{ids:?}");
        assert!(ids.contains(&"conversation.c.verbatim") && ids.contains(&"conversation.c.substituted"), "{ids:?}");
        assert!(imp.gaps.iter().all(|g| !g.reason.contains("no declared tool operation")), "{:?}", imp.gaps);
        let contracts: Vec<_> = imp.spec.tools.iter().flat_map(|t| t.contracts.clone()).collect();
        let rules = crate::explore::load_rules_file(&imp.declarations.file("rules.toml"), &contracts).unwrap();
        assert_eq!(rules.iter().map(|r| r.id.as_str()).collect::<Vec<_>>(), ["once"]);
        assert_eq!(crate::explore::load_tasks_file(&imp.declarations.file("tasks.toml")).unwrap()[0].id, "t1");
        let rep = crate::workload::import_report(&proj, &imp);
        assert_eq!(rep["declarations"]["digest"], imp.declarations.digest());
        // Without declarations: the project's own .geometer/ as before.
        let own = crate::workload::import(&proj, None).unwrap();
        assert!(own.recipes.iter().any(|r| r.id.as_str() == "task.own"));
        assert!(crate::workload::import_report(&proj, &own)["declarations"].is_null());
        assert_eq!(std::fs::read_dir(proj.join(".geometer")).unwrap().count(), 1, "the project is not written");
    }

    #[test]
    fn digest_covers_names_and_contents() {
        let t = tempfile::tempdir().unwrap();
        let e = Declarations::resolve(t.path(), Some(t.path())).unwrap();
        std::fs::write(t.path().join("tasks.toml"), "a").unwrap();
        let d1 = e.digest();
        std::fs::write(t.path().join("tasks.toml"), "b").unwrap();
        let d2 = e.digest();
        std::fs::rename(t.path().join("tasks.toml"), t.path().join("rules.toml")).unwrap();
        assert!(d1 != d2 && d2 != e.digest());
        // A kept regression does not move the declarations pin.
        let d3 = e.digest();
        std::fs::create_dir_all(t.path().join(REGRESSIONS_DIR)).unwrap();
        std::fs::write(t.path().join(REGRESSIONS_DIR).join("reg-1.json"), "{}").unwrap();
        assert_eq!(e.digest(), d3);
        // A generated directory's report and marker are not declarations.
        std::fs::write(t.path().join(INFERENCE_REPORT), "{\"questions_shown\": 1}").unwrap();
        std::fs::write(t.path().join(COMPLETE_MARKER), "").unwrap();
        assert_eq!(e.digest(), d3);
        assert_eq!(e.report()["digest"], e.digest());
    }
}
