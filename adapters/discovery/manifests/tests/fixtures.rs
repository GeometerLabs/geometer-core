//! Discovery on the owned R2 fixtures: targets, toolchains, ambiguities and
//! gaps with their evidence. Discovery is read-only: the fixtures' contents
//! are unchanged afterwards.

use geo_contracts::*;
use geo_discover::{Decisions, discover};
use std::path::PathBuf;

fn fx(name: &str) -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../../qualification/applications/r2").join(name)
}

fn graph(name: &str) -> ProjectGraph {
    discover(&fx(name), &Decisions::default()).unwrap()
}

fn test_target(g: &ProjectGraph) -> &Target {
    g.targets.iter().find(|t| t.kind == TargetKind::Test).expect("a test target")
}

#[test]
fn node_npm_uses_declared_engine_and_injects_junit() {
    let g = graph("node-npm");
    assert_eq!(g.modules.len(), 1);
    let m = &g.modules[0];
    assert_eq!(
        (m.ecosystem, m.toolchain.image.as_str(), m.toolchain.confidence),
        (Ecosystem::Javascript, "node:20-bookworm-slim", Confidence::Likely)
    );
    let t = test_target(&g);
    assert!(t.command.iter().any(|c| c.contains("--test-reporter=junit")), "{:?}", t.command);
    assert!(t.reports[0].starts_with("junit:/geo/out/"));
    assert!(g.targets.iter().any(|t| t.kind == TargetKind::Launch));
    // No dependencies: no install target needed.
    assert!(!g.targets.iter().any(|t| t.kind == TargetKind::Install));
    assert!(g.gaps.is_empty() && g.ambiguities.is_empty());
    assert!(t.facts.iter().any(|f| f.span.path == "package.json" && f.span.line.is_some()));
}

#[test]
fn workspaces_produce_member_modules_and_a_gap_for_the_untested_member() {
    let g = graph("node-workspaces");
    let paths: Vec<&str> = g.modules.iter().map(|m| m.path.as_str()).collect();
    assert_eq!(paths, vec![".", "packages/a", "packages/b"]);
    assert!(g.targets.iter().any(|t| t.kind == TargetKind::Test && t.cwd == "packages/a"));
    assert!(g.targets.iter().any(|t| t.kind == TargetKind::Install && t.cwd == "."));
    assert_eq!(g.gaps.len(), 1, "{:?}", g.gaps);
    assert!(g.gaps[0].subject.contains("packages/b"));
}

#[test]
fn python_pytest_with_test_extra() {
    let g = graph("python-pytest");
    let m = &g.modules[0];
    assert_eq!(m.toolchain.image, "python:3.11-slim-bookworm");
    let install = g.targets.iter().find(|t| t.kind == TargetKind::Install).unwrap();
    assert!(install.command[2].contains("-e '.[test]'"), "{:?}", install.command);
    assert_eq!(install.needs, vec!["network:prepare".to_string()]);
    let t = test_target(&g);
    assert_eq!(t.tool, "pytest");
    assert!(t.command.iter().any(|c| c.starts_with("--junitxml=")));
}

#[test]
fn untested_python_is_a_gap_not_a_target() {
    let g = graph("python-no-tests");
    assert!(!g.targets.iter().any(|t| t.kind == TargetKind::Test));
    assert_eq!(g.gaps.len(), 1);
    assert_eq!(g.gaps[0].capability, Capability::Execute);
    assert!(!g.gaps[0].needs_human);
}

#[test]
fn go_module_version_from_go_directive() {
    let g = graph("go-module");
    assert_eq!(
        (g.modules[0].toolchain.image.as_str(), g.modules[0].toolchain.confidence),
        ("golang:1.22-bookworm", Confidence::Certain)
    );
    assert_eq!(test_target(&g).reports, vec!["go-json:stdout".to_string()]);
}

#[test]
fn gradle_without_wrapper_uses_gradle_image_and_declared_java() {
    let g = graph("jvm-gradle");
    let m = &g.modules[0];
    assert_eq!((m.toolchain.version.as_str(), m.toolchain.image.as_str()), ("21", "gradle:8-jdk21"));
    let t = test_target(&g);
    assert!(t.command[2].contains("--offline test"));
    assert!(g.targets.iter().any(|t| t.kind == TargetKind::Install && t.needs == vec!["network:prepare".to_string()]));
}

#[test]
fn cmake_with_ctest() {
    let g = graph("native-cmake");
    assert_eq!(g.modules[0].ecosystem, Ecosystem::CCpp);
    assert!(test_target(&g).command[2].contains("ctest"));
}

#[test]
fn make_test_target_is_generic() {
    let g = graph("generic-make");
    assert_eq!(g.modules[0].ecosystem, Ecosystem::Generic);
    assert_eq!(test_target(&g).command, vec!["make".to_string(), "test".into()]);
}

#[test]
fn two_lockfiles_are_ambiguous_until_decided() {
    let g = graph("ambiguous-lockfiles");
    assert_eq!(g.ambiguities.len(), 1);
    assert_eq!(g.ambiguities[0].choices, vec!["npm".to_string(), "yarn".into()]);
    assert!(g.targets.is_empty(), "no targets while blocked: {:?}", g.targets);
    assert!(g.gaps.iter().any(|x| x.needs_human));
    let mut d = Decisions::default();
    d.choices.insert(("javascript:.".into(), "package manager".into()), "npm".into());
    let g = discover(&fx("ambiguous-lockfiles"), &d).unwrap();
    assert!(g.ambiguities.is_empty());
    assert!(g.targets.iter().any(|t| t.kind == TargetKind::Install && t.command[0] == "npm"));
}

#[test]
fn explicit_generic_targets() {
    let g = graph("explicit-generic");
    assert_eq!(g.modules[0].toolchain.image, "debian:bookworm-slim");
    assert_eq!(test_target(&g).command, vec!["sh".to_string(), "./selftest.sh".into()]);
}

#[test]
fn empty_directory_is_a_discovery_gap() {
    let t = tempfile::tempdir().unwrap();
    std::fs::write(t.path().join("notes.txt"), "hello").unwrap();
    let g = discover(t.path(), &Decisions::default()).unwrap();
    assert!(g.modules.is_empty());
    assert_eq!(g.gaps[0].capability, Capability::Discover);
    assert!(g.gaps[0].needs_human);
}

#[test]
fn revision_changes_with_content_and_graph_encodes() {
    let t = tempfile::tempdir().unwrap();
    std::fs::write(t.path().join("package.json"), r#"{"name":"x","scripts":{"test":"node --test"}}"#).unwrap();
    let a = discover(t.path(), &Decisions::default()).unwrap();
    std::fs::write(t.path().join("extra.js"), "1").unwrap();
    let b = discover(t.path(), &Decisions::default()).unwrap();
    assert_ne!(a.revision.digest, b.revision.digest);
    let bytes = b.encode();
    assert_eq!(ProjectGraph::decode(&bytes).unwrap(), b);
}

#[test]
fn repository_git_config_cannot_run_commands_during_discovery() {
    // A repository whose git config sets an fsmonitor hook: discovery must not execute it.
    let t = tempfile::tempdir().unwrap();
    let d = t.path();
    let marker = d.join("pwned");
    std::process::Command::new("git").arg("init").arg("-q").arg(d).status().unwrap();
    std::fs::write(d.join("package.json"), r#"{"name":"x"}"#).unwrap();
    let hook = d.join("hook.sh");
    std::fs::write(&hook, format!("#!/bin/sh\ntouch {}\n", marker.display())).unwrap();
    std::process::Command::new("chmod").arg("+x").arg(&hook).status().unwrap();
    std::process::Command::new("git")
        .arg("-C")
        .arg(d)
        .args(["config", "core.fsmonitor", hook.to_str().unwrap()])
        .status()
        .unwrap();
    discover(d, &Decisions::default()).unwrap();
    assert!(!marker.exists(), "fsmonitor hook executed during discovery");
}

#[test]
fn maven_resolves_the_test_provider_in_prepare_and_runs_offline() {
    let g = graph("jvm-maven");
    let m = &g.modules[0];
    assert_eq!((m.toolchain.version.as_str(), m.toolchain.image.as_str()), ("17", "maven:3.9-eclipse-temurin-17"));
    let install = g.targets.iter().find(|t| t.kind == TargetKind::Install).unwrap();
    assert!(install.command[2].contains("#geoResolveOnlyNoSuchMethod"));
    assert!(test_target(&g).command[2].contains(" -o test"));
}

#[test]
fn pnpm_from_package_manager_field_gets_a_prepare_step() {
    let g = graph("node-pnpm");
    let install = g.targets.iter().find(|t| t.kind == TargetKind::Install).expect("corepack prepare");
    assert_eq!(install.command[..2], ["corepack".to_string(), "pnpm".into()]);
    assert!(g.modules[0].facts.iter().any(|f| f.detail.starts_with("pnpm@9")));
}

#[test]
fn prisma_generate_migrate_seed_and_extra_suites() {
    let g = graph("node-prisma");
    let kinds: Vec<TargetKind> = g.targets.iter().map(|t| t.kind).collect();
    for k in [TargetKind::Generate, TargetKind::Migrate, TargetKind::Seed] {
        assert!(kinds.contains(&k), "{k:?} missing: {kinds:?}");
    }
    let gen_t = g.targets.iter().find(|t| t.kind == TargetKind::Generate && t.tool == "prisma").unwrap();
    assert_eq!(
        gen_t.command,
        vec!["npm".to_string(), "run".into(), "prisma:generate".into()],
        "the project's own generate script is preferred"
    );
    let mig = g.targets.iter().find(|t| t.kind == TargetKind::Migrate).unwrap();
    assert!(mig.command.join(" ").contains("migrate deploy"), "never migrate dev/reset");
    assert_eq!(mig.needs, vec!["service:postgres".to_string()]);
    let tests: Vec<&Target> = g.targets.iter().filter(|t| t.kind == TargetKind::Test).collect();
    assert_eq!(tests.len(), 2, "test and test:e2e");
    assert!(tests.iter().all(|t| t.reports[0].starts_with("jest-json:")));
    assert!(tests[1].command.join(" ").starts_with("npm run test:e2e -- --json"));
}

#[test]
fn prisma_without_migrations_is_a_gap_not_a_db_push() {
    let g = graph("node-prisma-no-migrations");
    assert!(!g.targets.iter().any(|t| t.kind == TargetKind::Migrate));
    assert!(g.gaps.iter().any(|x| x.subject.contains("database schema") && x.needs_human), "{:?}", g.gaps);
}

fn scratch(files: &[(&str, &str)]) -> tempfile::TempDir {
    let d = tempfile::tempdir().unwrap();
    for (p, c) in files {
        let f = d.path().join(p);
        std::fs::create_dir_all(f.parent().unwrap()).unwrap();
        std::fs::write(f, c).unwrap();
    }
    d
}

#[test]
fn a_python_project_that_uses_git_gets_git_in_the_sandbox_and_an_install_that_survives_a_missing_editable_hook() {
    // R12 development findings: GitPython refuses to import without the git executable (the slim image has none), and
    // a project on an old build backend (`poetry.masonry.api`) has no editable-install hook.
    let d = scratch(&[
        (
            "pyproject.toml",
            "[project]\nname = \"x\"\ndependencies = [\"GitPython>=3\"]\n[build-system]\nrequires = [\"poetry>=1.0\"]\nbuild-backend = \"poetry.masonry.api\"\n",
        ),
        ("tests/test_a.py", "import git\ndef test_a():\n    pass\n"),
    ]);
    let g = discover(d.path(), &Decisions::default()).unwrap();
    let install = g.targets.iter().find(|t| t.kind == TargetKind::Install).expect("an install target");
    let script = &install.command[2];
    let (git, editable) =
        (script.find("command -v git").expect("git ensured"), script.find("pip install -q -e .").unwrap());
    assert!(git < editable, "git first: {script}");
    assert!(script.contains("|| python -m pip install -q ."), "a plain install when the editable one fails: {script}");
    assert!(install.facts.iter().any(|f| f.kind == "git_added"));
    // Without git in the dependencies nothing is added.
    let d = scratch(&[
        ("pyproject.toml", "[project]\nname = \"x\"\ndependencies = [\"requests\"]\n"),
        ("tests/test_a.py", "def test_a():\n    pass\n"),
    ]);
    let g = discover(d.path(), &Decisions::default()).unwrap();
    let install = g.targets.iter().find(|t| t.kind == TargetKind::Install).unwrap();
    assert!(!install.command[2].contains("command -v git"), "{:?}", install.command);
}

#[test]
fn a_poetry_application_runs_on_its_declared_python_and_is_installed_with_poetry() {
    // R12 development finding (fastapi-realworld): `python = "^3.9"` under [tool.poetry.dependencies], an application
    // whose own name matches no directory (poetry-core cannot build it), locked with asyncpg 0.25 (no wheel for 3.12).
    let d = scratch(&[
        (
            "pyproject.toml",
            "[tool.poetry]\nname = \"realworld-app\"\nversion = \"0.0.0\"\n[tool.poetry.dependencies]\npython = \"^3.9\"\nfastapi = \"^0.79\"\n[tool.poetry.dev-dependencies]\npytest = \"^7\"\n[build-system]\nrequires = [\"poetry>=1.0\"]\nbuild-backend = \"poetry.masonry.api\"\n",
        ),
        ("poetry.lock", "# lock\n"),
        ("app/main.py", "x = 1\n"),
        ("tests/test_a.py", "def test_a():\n    pass\n"),
    ]);
    let g = discover(d.path(), &Decisions::default()).unwrap();
    assert_eq!(g.modules[0].toolchain.image, "python:3.9-slim-bookworm");
    let install = g.targets.iter().find(|t| t.kind == TargetKind::Install).expect("an install target");
    let script = &install.command[2];
    assert!(
        script.contains("poetry config virtualenvs.create false && poetry install --no-interaction --no-root"),
        "{script}"
    );
    assert!(script.contains("|| true; }"), "the project itself is installed only when it can be: {script}");
    assert!(install.facts.iter().any(|f| f.kind == "poetry_install"));
}

// ---- A project with a Python backend and a JavaScript front end in subfolders (OpenAI customer-service demo) ----

fn put(root: &std::path::Path, rel: &str, text: &str) {
    let p = root.join(rel);
    std::fs::create_dir_all(p.parent().unwrap()).unwrap();
    std::fs::write(p, text).unwrap();
}

#[test]
fn a_python_backend_in_a_subfolder_is_a_module_with_the_readme_launch_line() {
    let t = tempfile::tempdir().unwrap();
    put(t.path(), "python-backend/requirements.txt", "openai-agents==0.24.0\nfastapi\n");
    put(t.path(), "python-backend/main.py", "from fastapi import FastAPI\n");
    put(t.path(), "README.md", "Run:\n```\ncd python-backend\npython -m uvicorn main:app --reload --port 8000\n```\n");
    let g = discover(t.path(), &Decisions::default()).unwrap();
    let m = g.modules.iter().find(|m| m.id.as_str() == "python:python-backend").expect("python-backend module");
    assert_eq!(m.ecosystem, Ecosystem::Python);
    assert!(g.targets.iter().any(|x| x.kind == TargetKind::Install && x.cwd == "python-backend"));
    let launch = g.targets.iter().find(|x| x.kind == TargetKind::Launch).expect("launch target from the README");
    assert_eq!(launch.command, vec!["python", "-m", "uvicorn", "main:app", "--port", "8000"]);
    assert_eq!(launch.cwd, "python-backend");
}

#[test]
fn requirements_in_docs_tests_examples_or_without_python_source_are_ignored() {
    let t = tempfile::tempdir().unwrap();
    for d in ["docs", "tests", "examples/basic"] {
        put(t.path(), &format!("{d}/requirements.txt"), "mkdocs\n");
        put(t.path(), &format!("{d}/a.py"), "x = 1\n");
    }
    put(t.path(), "data/requirements.txt", "numpy\n"); // no Python source in it
    put(t.path(), "package.json", r#"{"name":"x","scripts":{"test":"node --test"}}"#);
    let g = discover(t.path(), &Decisions::default()).unwrap();
    assert!(g.modules.iter().all(|m| m.ecosystem != Ecosystem::Python), "{:?}", g.modules);
}

#[test]
fn both_lock_files_with_npm_scripts_pick_npm_without_a_question() {
    let t = tempfile::tempdir().unwrap();
    put(
        t.path(),
        "ui/package.json",
        r#"{"name":"ui","scripts":{"dev":"concurrently \"npm run dev:next\" \"npm run dev:server\"","dev:next":"npx next dev"},"dependencies":{"next":"15.0.0"}}"#,
    );
    put(t.path(), "ui/package-lock.json", "{}");
    put(t.path(), "ui/pnpm-lock.yaml", "lockfileVersion: 9\n");
    let g = discover(t.path(), &Decisions::default()).unwrap();
    assert!(g.ambiguities.is_empty(), "{:?}", g.ambiguities);
    let m = g.modules.iter().find(|m| m.id.as_str() == "javascript:ui").unwrap();
    let f = m.facts.iter().find(|f| f.kind == "package_manager").unwrap();
    assert_eq!(f.detail, "npm (because ui's scripts call npm)");
    assert!(g.targets.iter().any(|x| x.kind == TargetKind::Install && x.command[0] == "npm"));
}

#[test]
fn the_package_manager_field_beats_the_lock_files_and_the_readme_breaks_a_tie() {
    let t = tempfile::tempdir().unwrap();
    put(t.path(), "a/package.json", r#"{"name":"a","packageManager":"pnpm@9.1.0","scripts":{"dev":"npm run x"}}"#);
    put(t.path(), "a/package-lock.json", "{}");
    put(t.path(), "a/pnpm-lock.yaml", "x");
    put(t.path(), "b/package.json", r#"{"name":"b","scripts":{"test":"node --test"}}"#);
    put(t.path(), "b/package-lock.json", "{}");
    put(t.path(), "b/yarn.lock", "x");
    put(t.path(), "b/README.md", "Install with `yarn install`.\n");
    let g = discover(t.path(), &Decisions::default()).unwrap();
    assert!(g.ambiguities.is_empty(), "{:?}", g.ambiguities);
    let pm = |id: &str| {
        g.modules
            .iter()
            .find(|m| m.id.as_str() == id)
            .unwrap()
            .facts
            .iter()
            .find(|f| f.kind == "package_manager")
            .unwrap()
            .detail
            .clone()
    };
    assert_eq!(pm("javascript:a"), "pnpm@9.1.0");
    assert_eq!(pm("javascript:b"), "yarn (because the README installs with yarn)");
}
