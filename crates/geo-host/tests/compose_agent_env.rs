//! An agent the project's Compose file builds from its own image gets the model clients' standard settings, pointed at
//! the stand-in, like an agent in a Dockerfile-only project. A setting the Compose file names wins, and a service that
//! is not an agent is left alone.

use std::path::Path;

fn project(root: &Path) {
    std::fs::write(
        root.join("compose.yaml"),
        "services:\n  agent:\n    build: ./agent\n    environment:\n      GOOGLE_GEMINI_BASE_URL: http://mine.example\n  web:\n    build: ./web\n",
    )
    .unwrap();
    std::fs::create_dir_all(root.join("agent")).unwrap();
    std::fs::write(
        root.join("agent/Dockerfile"),
        "FROM python:3.12\nCOPY . /app\nCMD [\"python\", \"/app/agent.py\"]\n",
    )
    .unwrap();
    std::fs::write(root.join("agent/requirements.txt"), "google-genai\n").unwrap();
    std::fs::write(root.join("agent/agent.py"), "from google import genai\nclient = genai.Client()\nclient.models.generate_content(model='gemini-2.0-flash', contents='hi')\n").unwrap();
    std::fs::create_dir_all(root.join("web")).unwrap();
    std::fs::write(root.join("web/Dockerfile"), "FROM nginx\n").unwrap();
}

#[test]
fn a_compose_agent_in_its_own_image_gets_the_stand_in_settings_and_keeps_its_own() {
    let d = tempfile::tempdir().unwrap();
    let root = d.path().canonicalize().unwrap();
    project(&root);
    let graph = geo_discover::discover(&root, &Default::default()).unwrap();
    let spec = geo_host::envs::plan_for_runs(&root, &graph, None).unwrap().spec;
    assert!(spec.source.starts_with("compose:"), "{}", spec.source);
    let env_of = |id: &str| spec.services.iter().find(|s| s.id.as_str() == id).unwrap().env.clone();
    let agent = env_of("agent");
    assert_eq!(agent["GOOGLE_GEMINI_BASE_URL"], "http://mine.example", "the project's own setting wins");
    assert_eq!(agent["OPENAI_BASE_URL"], "http://model.example/v1");
    assert_eq!(agent["ANTHROPIC_BASE_URL"], "http://model.example");
    assert!(agent["GEMINI_API_KEY"].starts_with("test-"), "a test key, never a real one");
    assert!(!env_of("web").contains_key("OPENAI_BASE_URL"), "a service that is not an agent is left alone");
}
