//! Zero-configuration fidelity (ADR-0025), offline and end to end: what inference writes for a GitHub-shaped
//! project goes through the environment's spec builder into the recording double, which serves the diff media
//! type a reviewer asks for (villesau/ai-codereviewer sends `Accept: application/vnd.github.v3.diff`).

use geo_gateway::double::recording::{Double, parse_spec};
use geo_gateway::http::Request;
use geo_infer::{Answers, Declared, Project, Svc, infer};

fn double_for_github_project() -> Double {
    let d = tempfile::tempdir().unwrap();
    let p = Project {
        root: d.path().to_path_buf(),
        has_compose: true,
        services: vec![Svc {
            id: "agent".into(),
            application: true,
            context: Some(".".into()),
            dockerfile: Some("Dockerfile".into()),
            env: [("GITHUB_API_URL".to_string(), "http://github.example/api/v3".to_string())].into(),
            ..Default::default()
        }],
        ..Default::default()
    };
    let out = infer(&p, &Declared::default(), &Answers::new(), &[], false);
    let tools = tempfile::tempdir().unwrap();
    for (rel, text) in &out.files {
        let f = tools.path().join(rel);
        std::fs::create_dir_all(f.parent().unwrap()).unwrap();
        std::fs::write(f, text).unwrap();
    }
    let (parsed, _, problems) = geo_env::tools::parse_file_at(&out.tools_toml, Some(tools.path())).unwrap();
    assert!(problems.is_empty(), "{problems:?}");
    let t = parsed.iter().find(|t| t.tool.as_str() == "github").expect("github tool");
    Double::new(parse_spec(&t.seed[geo_env::tools::SPEC_SEED]).unwrap())
}

fn get(d: &Double, path: &str, accept: Option<&str>) -> geo_gateway::http::Response {
    d.handle(&Request {
        method: "GET".into(),
        path: path.into(),
        headers: accept.map(|a| vec![("Accept".to_string(), a.to_string())]).unwrap_or_default(),
        body: vec![],
    })
}

#[test]
fn the_diff_media_type_is_answered_with_a_diff_built_from_the_files_the_description_shows() {
    let d = double_for_github_project();
    let pull = "/api/v3/repos/octocat/Hello-World/pulls/1347";
    let r = get(&d, pull, Some("application/vnd.github.v3.diff"));
    assert_eq!(r.status, 200);
    let text = String::from_utf8(r.body.clone()).unwrap();
    assert!(text.starts_with("diff --git a/"), "{text}");
    assert!(text.contains("\n@@ "), "{text}");
    let ct = geo_gateway::http::header(&r.headers, "content-type").unwrap();
    assert!(ct.starts_with("application/vnd.github.diff"), "{ct}");
    // The patch form is a mail-format patch of the same files.
    let p = String::from_utf8(get(&d, pull, Some("application/vnd.github.patch")).body).unwrap();
    assert!(p.starts_with("From ") && p.contains("diff --git a/"), "{p}");
    // Everything else stays JSON: the default, the JSON media types, no Accept.
    for accept in [None, Some("application/vnd.github+json"), Some("application/json"), Some("*/*")] {
        let v: serde_json::Value = serde_json::from_slice(&get(&d, pull, accept).body).unwrap();
        assert_eq!(v["number"], 1347, "{accept:?}");
    }
    // A comparison embeds its files: the text comes from the response's own `files`, with no sibling operation.
    let c = get(&d, "/api/v3/repos/octocat/Hello-World/compare/main...topic", Some("application/vnd.github.diff"));
    let ctext = String::from_utf8(c.body).unwrap();
    assert!(ctext.starts_with("diff --git a/"), "{ctext}");
}
