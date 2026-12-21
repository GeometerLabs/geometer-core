//! Zero-configuration onboarding (ADR-0018) without a container runtime: inference over de-declared
//! copies of the qualification fixtures, the merge with declarations, the one grouped question and
//! its answers, generated declarations kept in the home (never in the project), export for review.

use geo_host::Home;
use geo_host::app::{self};
use geo_host::decl::Declarations;
use geo_host::infer;
use std::path::{Path, PathBuf};

static SERIAL: std::sync::Mutex<()> = std::sync::Mutex::new(());

fn serial() -> std::sync::MutexGuard<'static, ()> {
    SERIAL.lock().unwrap_or_else(|e| e.into_inner())
}

fn fixture(rel: &str) -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../qualification/applications").join(rel)
}

fn copy_dir(from: &Path, to: &Path) {
    std::fs::create_dir_all(to).unwrap();
    for e in std::fs::read_dir(from).unwrap().flatten() {
        let p = e.path();
        let t = to.join(e.file_name());
        if p.is_dir() {
            if e.file_name() == "node_modules" {
                continue;
            }
            copy_dir(&p, &t);
        } else {
            std::fs::copy(&p, &t).unwrap();
        }
    }
}

/// Every file of a tree with its content, sorted: proof that nothing was written.
fn tree(root: &Path) -> Vec<(String, Vec<u8>)> {
    let mut out = vec![];
    let mut stack = vec![root.to_path_buf()];
    while let Some(d) = stack.pop() {
        for e in std::fs::read_dir(&d).unwrap().flatten() {
            let p = e.path();
            if p.is_dir() {
                stack.push(p);
            } else {
                out.push((p.strip_prefix(root).unwrap().to_string_lossy().into_owned(), std::fs::read(&p).unwrap()));
            }
        }
    }
    out.sort();
    out
}

fn de_declared_refund_agent() -> tempfile::TempDir {
    let d = tempfile::tempdir().unwrap();
    copy_dir(&fixture("r4/refund-agent"), d.path());
    std::fs::remove_dir_all(d.path().join(".geometer")).unwrap();
    d
}

#[test]
fn a_de_declared_refund_agent_is_onboarded_from_its_code_and_nothing_is_written_to_it() {
    let _s = serial();
    let home_dir = tempfile::tempdir().unwrap();
    let home = Home::open(home_dir.path()).unwrap();
    let proj = de_declared_refund_agent();
    let before = tree(proj.path());
    let r = infer::preview(&home, proj.path(), None).unwrap();
    assert_eq!(tree(proj.path()), before, "the project is not written");
    assert_eq!(r["active"], true);
    assert!(r["question"].is_null(), "no question: everything was found: {r:#}");
    let tools: Vec<&str> =
        r["inferred"]["tools"].as_array().unwrap().iter().map(|t| t["id"].as_str().unwrap()).collect();
    assert_eq!(tools, ["mail", "payments"]);
    let payments = r["inferred"]["tools"].as_array().unwrap().iter().find(|t| t["id"] == "payments").unwrap();
    assert_eq!(payments["reads"], 1, "GET /v1/refunds is a read");
    assert_eq!(payments["effects"], 1, "POST /v1/refunds is an effect");
    let tasks: Vec<&str> =
        r["inferred"]["tasks"].as_array().unwrap().iter().map(|t| t["id"].as_str().unwrap()).collect();
    assert_eq!(tasks, ["agent-py-run", "agent-py-run-twice", "agent-ts-run", "agent-ts-run-twice"]);
    // Every inferred fact says where it came from and how sure it is.
    for f in r["facts"].as_array().unwrap() {
        assert!(f["source"].as_str().is_some_and(|s| !s.is_empty()) && f["confidence"].as_str().is_some(), "{f}");
    }
    // The generated declarations live in the home, keyed by revision, and plan like hand-written ones.
    let dir = PathBuf::from(r["dir"].as_str().unwrap());
    assert!(dir.starts_with(home_dir.path()));
    let decl = Declarations::resolve(proj.path(), Some(&dir)).unwrap();
    let tasks = geo_host::explore::load_tasks_file(&decl.file("tasks.toml")).unwrap();
    assert_eq!(tasks.len(), 4);
    let graph = geo_discover::discover(proj.path(), &Default::default()).unwrap();
    let spec = geo_env::plan::plan_with_declarations(proj.path(), &graph, decl.for_plan()).unwrap().spec;
    let contracts: Vec<_> = spec.tools.iter().flat_map(|t| t.contracts.clone()).collect();
    let by = |t: &str, o: &str| contracts.iter().find(|c| c.tool.as_str() == t && c.operation == o).unwrap();
    assert_eq!(by("payments", "list_refunds").effect_class, geo_contracts::EffectClass::Read);
    assert_eq!(by("payments", "create_refund").effect_class, geo_contracts::EffectClass::Effect);
    // Deterministic: the same inputs give the same directory.
    let again = infer::preview(&home, proj.path(), None).unwrap();
    assert_eq!(again["dir"], r["dir"]);
}

#[test]
fn declared_files_win_and_the_merge_report_says_what_agrees_and_conflicts() {
    let _s = serial();
    let home_dir = tempfile::tempdir().unwrap();
    let home = Home::open(home_dir.path()).unwrap();
    let proj = tempfile::tempdir().unwrap();
    copy_dir(&fixture("r4/refund-agent"), proj.path());
    let r = infer::preview(&home, proj.path(), None).unwrap();
    // Complete declarations: nothing to add, the project's own files are used as they are.
    assert_eq!(r["active"], false);
    assert!(r["dir"].is_null());
    assert_eq!(r["merge"]["files"]["tools.toml"], "declared");
    assert_eq!(r["merge"]["winner"], "declared");
    assert!(r["declared"]["tools"].as_array().unwrap().iter().any(|t| t == "payments"));
    // Inference alone agrees with the declared refund route (a POST is an effect) and the declared
    // idempotency header, and differs on the intent key: the merge report lists it, declared kept.
    let agree: Vec<&str> = r["merge"]["agree"].as_array().unwrap().iter().map(|x| x.as_str().unwrap()).collect();
    let conflicts: Vec<String> =
        r["merge"]["conflicts"].as_array().unwrap().iter().map(|c| format!("{}:{}", c["subject"], c["what"])).collect();
    assert!(
        agree.iter().any(|a| a.starts_with("payments.") || a.starts_with("mail.")) || !conflicts.is_empty(),
        "{r:#}"
    );
    for c in r["merge"]["conflicts"].as_array().unwrap() {
        assert_eq!(c["kept"], "declared");
    }
    // Only the tasks removed: tools/rules stay declared, tasks are inferred and appended nowhere else.
    std::fs::remove_file(proj.path().join(".geometer/tasks.toml")).unwrap();
    let r = infer::preview(&home, proj.path(), None).unwrap();
    assert_eq!(r["active"], true);
    assert_eq!(r["merge"]["files"]["tools.toml"], "declared");
    assert_eq!(r["merge"]["files"]["tasks.toml"], "inferred");
    assert!(
        std::fs::read_to_string(PathBuf::from(r["dir"].as_str().unwrap()).join("tools.toml"))
            .unwrap()
            .contains("acct-shop-1")
    );
    assert!(!proj.path().join(".geometer/tasks.toml").exists(), "still not written to the project");
}

#[test]
fn an_agent_with_no_way_to_start_it_gets_one_question_and_an_answer_settles_it() {
    let _s = serial();
    let home_dir = tempfile::tempdir().unwrap();
    let home = Home::open(home_dir.path()).unwrap();
    let proj = tempfile::tempdir().unwrap();
    std::fs::write(proj.path().join("compose.yaml"), "services:\n  bot:\n    build: .\n    environment:\n      OPENAI_BASE_URL: http://model.example/v1\n      TOOLS_URL: http://tools.example\n    command: [\"sleep\", \"infinity\"]\n").unwrap();
    std::fs::write(proj.path().join("Dockerfile"), "FROM python:3.12-slim\nWORKDIR /srv\nCOPY . .\n").unwrap();
    std::fs::write(proj.path().join("worker.py"), "import openai\nimport os\nBASE = os.environ['TOOLS_URL']\n")
        .unwrap();
    let r = infer::preview(&home, proj.path(), None).unwrap();
    let items = r["question"]["items"].as_array().unwrap();
    assert_eq!(items.len(), 1, "{r:#}");
    assert_eq!(items[0]["id"], "start:bot");
    assert!(items[0]["ask"].as_str().unwrap().starts_with("Which command starts your agent"));
    assert!(!items[0]["suggested"].as_str().unwrap().is_empty());
    assert_eq!(r["interventions"]["questions_shown"], 1);
    assert_eq!(r["interventions"]["answers"], 0);
    // Answering settles it, and the answer is a counted intervention.
    infer::answer(&home, proj.path(), "start:bot", "python /srv/worker.py").unwrap();
    let r = infer::preview(&home, proj.path(), None).unwrap();
    assert!(r["question"].is_null(), "{r:#}");
    assert_eq!(r["interventions"]["answers"], 1);
    let tasks = r["inferred"]["tasks"].as_array().unwrap();
    assert!(tasks.iter().any(|t| t["run"] == "python /srv/worker.py" && t["source"] == "you_answered"), "{tasks:?}");
}

#[test]
fn the_readiness_screen_reports_what_was_found_and_the_one_question_in_plain_words() {
    let _s = serial();
    let home_dir = tempfile::tempdir().unwrap();
    let home = Home::open(home_dir.path()).unwrap();
    let proj = de_declared_refund_agent();
    let p = app::open_project(&home, proj.path(), None).unwrap();
    let r = app::inspect(&home, &p.id, &|_, _, _| {}).unwrap();
    assert_eq!(r["can_check"], true, "{r:#}");
    assert!(r["needs"].as_array().unwrap().is_empty(), "{:?}", r["needs"]);
    let auto = &r["auto"];
    assert_eq!(auto["active"], true);
    let texts: Vec<&str> = auto["items"].as_array().unwrap().iter().map(|i| i["text"].as_str().unwrap()).collect();
    assert!(texts.iter().any(|t| t.contains("payments.example") && t.contains("simulated service")), "{texts:?}");
    // Still named as a stand-in, in plain words (design phase 2 retired "scripted").
    assert!(texts.iter().any(|t| t.contains("a stand-in that gives the same answers every time")), "{texts:?}");
    assert!(texts.iter().any(|t| t.contains("same request twice")), "{texts:?}");
    // No Geometer vocabulary in the plain text.
    let plain = serde_json::to_string(&(&r["summary"], &r["found"], &auto["items"])).unwrap().to_lowercase();
    for w in [
        "campaign",
        "trial",
        "witness",
        "permit",
        "dpor",
        "frontier",
        "invariant",
        "actiongraph",
        "contract",
        "double",
        "footprint",
        "intent key",
        "effect class",
    ] {
        assert!(!plain.contains(w), "{w} in {plain}");
    }
    // A project that cannot be run at all: exactly one grouped question.
    let empty = tempfile::tempdir().unwrap();
    let p2 = app::open_project(&home, empty.path(), None).unwrap();
    let r2 = app::inspect(&home, &p2.id, &|_, _, _| {}).unwrap();
    let needs = r2["needs"].as_array().unwrap();
    assert_eq!(needs.len(), 1);
    assert_eq!(needs[0]["id"], "question");
    assert_eq!(needs[0]["items"][0]["id"], "nothing");
}

#[test]
fn save_declarations_exports_for_review_and_never_overwrites() {
    let _s = serial();
    let home_dir = tempfile::tempdir().unwrap();
    let home = Home::open(home_dir.path()).unwrap();
    let proj = de_declared_refund_agent();
    let dest = tempfile::tempdir().unwrap();
    let files = infer::export(&home, proj.path(), None, dest.path()).unwrap();
    let names: Vec<String> =
        files.iter().map(|f| f.strip_prefix(dest.path()).unwrap().to_string_lossy().into_owned()).collect();
    assert!(names.contains(&"tools.toml".to_string()) && names.contains(&"tasks.toml".to_string()), "{names:?}");
    assert!(!names.iter().any(|n| n.contains("inference.json") || n.contains(".complete")));
    assert!(std::fs::read_to_string(dest.path().join("tools.toml")).unwrap().contains("inferred"));
    assert!(infer::export(&home, proj.path(), None, dest.path()).is_err(), "a second export must not overwrite");
    assert!(!proj.path().join(".geometer").exists());
}

/// Ask once (ADR-0025): an answer settles its question for later revisions, and is set aside, so the question
/// is asked again, only when the facts the question rests on change.
#[test]
fn an_answer_is_kept_across_revisions_until_its_question_changes() {
    let _s = serial();
    let home_dir = tempfile::tempdir().unwrap();
    let home = Home::open(home_dir.path()).unwrap();
    let proj = tempfile::tempdir().unwrap();
    let write = |worker: &str| {
        std::fs::write(proj.path().join("compose.yaml"), "services:\n  bot:\n    build: .\n    environment:\n      OPENAI_BASE_URL: http://model.example/v1\n      TOOLS_URL: http://tools.example\n    command: [\"sleep\", \"infinity\"]\n").unwrap();
        std::fs::write(proj.path().join("Dockerfile"), "FROM python:3.12-slim\nWORKDIR /srv\nCOPY . .\n").unwrap();
        std::fs::write(proj.path().join("worker.py"), worker).unwrap();
    };
    write("import openai\nimport os\nBASE = os.environ['TOOLS_URL']\n");
    let r = infer::preview(&home, proj.path(), None).unwrap();
    assert_eq!(r["question"]["items"][0]["id"], "start:bot");
    infer::answer(&home, proj.path(), "start:bot", "python /srv/worker.py").unwrap();
    assert!(infer::preview(&home, proj.path(), None).unwrap()["question"].is_null());
    // A later revision (the code changed, the question did not): never asked again.
    write("import openai\nimport os\nBASE = os.environ['TOOLS_URL']\nprint('changed')\n");
    let r = infer::preview(&home, proj.path(), None).unwrap();
    assert!(r["question"].is_null(), "{r:#}");
    assert_eq!(r["stale_answers"].as_array().unwrap().len(), 0);
    assert_eq!(r["interventions"]["questions_shown"], 1);
    // The facts the question rests on change, so it reads differently: the old answer is set aside and the
    // question is asked again. (Simulated by recording the answer under a digest of another wording.)
    let mut d: serde_json::Value = home
        .store
        .get_kv(infer::NS_DIGESTS, &proj.path().canonicalize().unwrap().to_string_lossy())
        .unwrap()
        .map(|b| serde_json::from_slice(&b).unwrap())
        .unwrap();
    d["answered"]["start:bot"] = serde_json::json!("0000000000000000");
    home.store
        .put_kv(
            infer::NS_DIGESTS,
            &proj.path().canonicalize().unwrap().to_string_lossy(),
            &serde_json::to_vec(&d).unwrap(),
        )
        .unwrap();
    let r = infer::preview(&home, proj.path(), None).unwrap();
    assert_eq!(r["stale_answers"], serde_json::json!(["start:bot"]), "{r:#}");
    assert_eq!(r["question"]["items"][0]["id"], "start:bot");
}

#[test]
fn a_dockerfile_that_does_not_build_gives_way_to_the_actions_committed_bundle() {
    // R12 development finding (ChatGPT-CodeReview): the project's own Dockerfile installs with `yarn` on an image
    // its dependencies no longer support, so the inferred agent service could not be built. The project is also a
    // node Action with a committed bundle: once a build of the service has failed, the environment is the Action's.
    let _s = serial();
    let home_dir = tempfile::tempdir().unwrap();
    let home = Home::open(home_dir.path()).unwrap();
    let proj = tempfile::tempdir().unwrap();
    let write = |p: &str, c: &str| {
        let f = proj.path().join(p);
        std::fs::create_dir_all(f.parent().unwrap()).unwrap();
        std::fs::write(f, c).unwrap();
    };
    write(
        "Dockerfile",
        "FROM node:18-slim\nWORKDIR /usr/src/app\nCOPY package.json yarn.lock ./\nRUN yarn install --production --frozen-lockfile\nCOPY . .\nCMD [\"yarn\", \"start\"]\n",
    );
    write(
        "package.json",
        "{\"name\":\"bot\",\"dependencies\":{\"openai\":\"^4\"},\"scripts\":{\"start\":\"probot run\"}}",
    );
    write(
        "action.yml",
        "name: bot\ninputs:\n  GITHUB_TOKEN: {required: true}\n  OPENAI_API_KEY: {required: true}\nruns:\n  using: node20\n  main: action/index.cjs\n",
    );
    write("action/index.cjs", "const OpenAI = require('openai'); process.env.GITHUB_REPOSITORY;\n");
    let first = infer::resolve(&home, proj.path(), None, false, &|_| {}).unwrap();
    let dir = first.dir.clone().unwrap();
    let compose = std::fs::read_to_string(dir.join("compose.yaml")).unwrap();
    assert!(compose.contains("dockerfile: \"Dockerfile\""), "the project's own Dockerfile first: {compose}");
    // A failure that is not a build of the agent leaves the choice alone.
    assert!(!infer::note_build_failure(&home, proj.path(), Some(&dir), &anyhow::anyhow!("no such network")));
    let err = anyhow::anyhow!(
        "build of agent failed: error minimatch@10.0.1: The engine \"node\" is incompatible with this module.\nERROR: failed to solve: process \"/bin/sh -c yarn install\" did not complete successfully"
    );
    assert!(infer::note_build_failure(&home, proj.path(), Some(&dir), &err), "recorded");
    assert!(!infer::note_build_failure(&home, proj.path(), Some(&dir), &err), "recorded once");
    let second = infer::resolve(&home, proj.path(), None, false, &|_| {}).unwrap();
    let compose = std::fs::read_to_string(second.dir.clone().unwrap().join("compose.yaml")).unwrap();
    assert!(compose.contains("action.Dockerfile"), "{compose}");
    let facts = second.report["facts"].as_array().unwrap();
    assert!(
        facts
            .iter()
            .any(|f| f["source"] == "dockerfile_build_failed" && f["detail"].as_str().unwrap().contains("minimatch")),
        "{facts:?}"
    );
}
