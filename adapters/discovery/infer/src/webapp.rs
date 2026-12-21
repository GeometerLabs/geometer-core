//! An environment for a plain web application: a project with no Compose file and no Dockerfile whose
//! modules have a `launch` target, listen on a port and serve routes. The toolchain image Geometer already
//! works out for running the project's tests becomes the application image, built from the same install
//! and generate commands (the build is the prepare phase, the only one with a network), and the container
//! then applies the project's own migrations and seed against the planned backing services and starts the
//! app. The Compose model and the generated Dockerfile live in the inferred declarations directory;
//! nothing is written into the project.

use crate::util::q;
use crate::{Conf, Fact, Project, WebApp, fact};
use std::collections::BTreeMap;

pub const DOCKERFILE_SUFFIX: &str = "webapp.Dockerfile";

/// Quote one word for `/bin/sh`.
fn sh(w: &str) -> String {
    if !w.is_empty() && w.chars().all(|c| c.is_ascii_alphanumeric() || "-_./=:@%+,".contains(c)) {
        w.to_string()
    } else {
        format!("'{}'", w.replace('\'', "'\\''"))
    }
}

fn dir(cwd: &str) -> String {
    let c = cwd.trim_start_matches("./").trim_matches('/');
    if c.is_empty() || c == "." { "/app".into() } else { format!("/app/{c}") }
}

fn line(argv: &[String]) -> String {
    argv.iter().map(|w| sh(w)).collect::<Vec<_>>().join(" ")
}

/// A command that exits 0 once something accepts TCP connections on the port, using only the toolchain's runtime.
pub fn port_check(ecosystem: &str, port: u16) -> Option<Vec<String>> {
    let script = match ecosystem {
        "javascript" => format!(
            "const s=require('net').connect({port},'127.0.0.1');s.on('connect',()=>process.exit(0));s.on('error',()=>process.exit(1));"
        ),
        "python" => format!(
            "import socket,sys;s=socket.socket();s.settimeout(2);sys.exit(0 if s.connect_ex(('127.0.0.1',{port}))==0 else 1)"
        ),
        _ => return None,
    };
    let (bin, flag) = if ecosystem == "javascript" { ("node", "-e") } else { ("python", "-c") };
    Some(vec!["CMD".into(), bin.into(), flag.into(), script])
}

/// Whether an application service can be made for this module (the runtime must be one the readiness check knows).
pub fn supported(a: &WebApp) -> bool {
    !a.launch.is_empty() && a.port != 0 && port_check(&a.ecosystem, a.port).is_some()
}

pub fn dockerfile(a: &WebApp) -> String {
    let mut d = format!(
        "# inferred by Geometer: {} has no Compose file or Dockerfile; this image runs it from its toolchain image.\n# The build is the prepare phase (network available); the container applies migrations and the seed, then starts the app.\nFROM {}\nWORKDIR /app\nCOPY . .\n",
        a.module, a.image
    );
    let env: String = a.build_env.iter().map(|(k, v)| format!("{k}={} ", sh(v))).collect();
    for (cwd, argv, generate) in
        a.install.iter().map(|(c, a)| (c, a, false)).chain(a.generate.iter().map(|(c, a)| (c, a, true)))
    {
        d.push_str(&format!("WORKDIR {}\n", dir(cwd)));
        // Generators read project configuration that may require the service bindings (Prisma's config needs DATABASE_URL).
        if generate && !env.is_empty() {
            d.push_str(&format!("RUN env {env}{}\n", line(argv)));
        } else {
            d.push_str(&format!("RUN {}\n", line(argv)));
        }
    }
    d
}

fn service_id(a: &WebApp, taken: &[String]) -> String {
    let base = if a.path == "." || a.path.is_empty() {
        "app".to_string()
    } else {
        a.path.trim_matches('/').chars().map(|c| if c.is_ascii_alphanumeric() { c } else { '-' }).collect()
    };
    let mut id = base.clone();
    let mut n = 2;
    while taken.contains(&id) {
        id = format!("{base}-{n}");
        n += 1;
    }
    id
}

pub struct Synth {
    pub yaml: String,
    pub files: BTreeMap<String, String>,
    pub facts: Vec<Fact>,
}

/// The Compose model and Dockerfiles for the project's web applications; None when it has none.
pub fn synthesize(project: &Project) -> Option<Synth> {
    if !["Dockerfile", "docker/Dockerfile", "Dockerfile.agent"].iter().all(|f| !project.root.join(f).is_file()) {
        return None;
    }
    let apps: Vec<&WebApp> = project.web_apps.iter().filter(|a| supported(a)).collect();
    if apps.is_empty() {
        return None;
    }
    let mut files = BTreeMap::new();
    let mut facts = vec![];
    let mut ids: Vec<String> = vec![];
    let mut y = String::from(
        "# inferred by Geometer: the project has no Compose file or Dockerfile, so its web application\n# is run from the toolchain image Geometer uses for its tests, with the backing services it needs.\nservices:\n",
    );
    // Backing services, once.
    let mut backing: BTreeMap<String, &crate::Backing> = BTreeMap::new();
    for a in &apps {
        for b in &a.backing {
            backing.entry(b.id.clone()).or_insert(b);
        }
    }
    for b in backing.values() {
        y.push_str(&format!("  {}:\n    image: {}\n", b.id, q(&b.image)));
        if !b.env.is_empty() {
            y.push_str("    environment:\n");
            for (k, v) in &b.env {
                y.push_str(&format!("      {k}: {}\n", q(v)));
            }
        }
        facts.push(fact(
            "environment",
            &b.id,
            format!(
                "backing service {} ({}) is planned for the application, as for the project's tests ({})",
                b.id, b.image, b.why
            ),
            "module_targets",
            b.at.clone(),
            Conf::Likely,
        ));
    }
    for a in &apps {
        let id = service_id(a, &ids);
        ids.push(id.clone());
        let df = format!("{id}.{DOCKERFILE_SUFFIX}");
        files.insert(df.clone(), dockerfile(a));
        // migrate, seed, launch in order; the first failure ends the container with its output.
        let mut steps: Vec<String> = vec![];
        for (cwd, argv) in a.migrate.iter().chain(a.seed.iter()) {
            steps.push(format!("(cd {} && {})", dir(cwd), line(argv)));
        }
        steps.push(format!("cd {} && exec {}", dir(&a.launch_cwd), line(&a.launch)));
        let script = steps.join(" && ");
        y.push_str(&format!("  {id}:\n    build:\n      context: .\n      dockerfile: {}\n    environment:\n", q(&df)));
        let mut env = a.bindings.clone();
        env.entry("PORT".into()).or_insert_with(|| a.port.to_string());
        for (k, v) in &env {
            y.push_str(&format!("      {k}: {}\n", q(v)));
        }
        y.push_str(&format!("    command: [\"sh\", \"-c\", {}]\n", q(&script)));
        if let Some(h) = port_check(&a.ecosystem, a.port) {
            let items: Vec<String> = h.iter().map(|s| q(s)).collect();
            y.push_str(&format!("    healthcheck:\n      test: [{}]\n", items.join(", ")));
        }
        if !a.backing.is_empty() {
            y.push_str("    depends_on:\n");
            for b in &a.backing {
                y.push_str(&format!("      - {}\n", b.id));
            }
        }
        let n = |v: &Vec<(String, Vec<String>)>| v.len();
        facts.push(fact(
            "environment",
            &id,
            format!(
                "no Compose file or Dockerfile: module {} is run from {} (built with {} install and {} generate step(s)); at start it applies {} migration and {} seed command(s), then launches `{}` and waits for port {}",
                a.module, a.image, n(&a.install), n(&a.generate), n(&a.migrate), n(&a.seed), line(&a.launch), a.port
            ),
            "module_targets",
            a.at.clone(),
            Conf::Likely,
        ));
        facts.push(fact(
            "environment",
            &id,
            format!("listens on port {}", a.port),
            "source_code",
            a.port_at.clone(),
            Conf::Likely,
        ));
        for (k, v) in &a.bindings {
            let shown =
                if v.contains("://") { v.split("://").next().unwrap_or("").to_string() + "://..." } else { v.clone() };
            facts.push(fact(
                "environment",
                &id,
                format!("{k} is bound to the planned backing service ({shown})"),
                "module_targets",
                a.at.clone(),
                Conf::Likely,
            ));
        }
    }
    Some(Synth { yaml: y, files, facts })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::Backing;

    pub fn app() -> WebApp {
        WebApp {
            module: "javascript:.".into(),
            path: ".".into(),
            ecosystem: "javascript".into(),
            image: "node:22-bookworm-slim".into(),
            install: vec![(".".into(), vec!["npm".into(), "ci".into()])],
            generate: vec![(".".into(), vec!["npm".into(), "run".into(), "prisma:generate".into()])],
            migrate: vec![(".".into(), vec!["npx".into(), "prisma".into(), "migrate".into(), "deploy".into()])],
            seed: vec![(".".into(), vec!["npx".into(), "prisma".into(), "db".into(), "seed".into()])],
            launch: vec!["npm".into(), "start".into()],
            launch_cwd: ".".into(),
            port: 8001,
            port_at: "src/main.ts".into(),
            at: "package.json".into(),
            bindings: [("DATABASE_URL".to_string(), "postgres://postgres:geometer@postgres:5432/app".to_string())]
                .into(),
            build_env: [("DATABASE_URL".to_string(), "postgres://postgres:geometer@postgres:5432/app".to_string())]
                .into(),
            backing: vec![Backing {
                id: "postgres".into(),
                image: "postgres:16-alpine".into(),
                env: [("POSTGRES_DB".to_string(), "app".to_string())].into(),
                why: "@prisma/client".into(),
                at: "package.json".into(),
            }],
        }
    }

    #[test]
    fn a_launchable_module_becomes_a_service_with_its_backing_services() {
        let p = Project { web_apps: vec![app()], ..Default::default() };
        let s = synthesize(&p).unwrap();
        let y: serde_yaml_ng::Value = serde_yaml_ng::from_str(&s.yaml).unwrap();
        let app = &y["services"]["app"];
        assert_eq!(app["build"]["dockerfile"], "app.webapp.Dockerfile");
        assert_eq!(app["depends_on"][0], "postgres");
        assert_eq!(y["services"]["postgres"]["image"], "postgres:16-alpine");
        let cmd = app["command"][2].as_str().unwrap();
        assert!(
            cmd.find("migrate").unwrap() < cmd.find("seed").unwrap()
                && cmd.find("seed").unwrap() < cmd.find("exec npm start").unwrap(),
            "{cmd}"
        );
        assert!(app["healthcheck"]["test"][3].as_str().unwrap().contains("8001"));
        let df = &s.files["app.webapp.Dockerfile"];
        assert!(
            df.starts_with("# inferred") && df.contains("FROM node:22-bookworm-slim") && df.contains("RUN npm ci\n"),
            "{df}"
        );
        assert!(
            df.contains("RUN env DATABASE_URL=postgres://postgres:geometer@postgres:5432/app npm run prisma:generate"),
            "{df}"
        );
        assert!(s.facts.iter().all(|f| !f.source.is_empty() && !f.at.is_empty()));
        assert!(s.facts.iter().any(|f| f.detail.contains("port 8001")));
    }

    #[test]
    fn infer_emits_the_model_and_files_unless_the_project_has_a_compose_file_or_dockerfile() {
        let d = tempfile::tempdir().unwrap();
        let p = Project { root: d.path().to_path_buf(), web_apps: vec![app()], ..Default::default() };
        let inf = crate::infer(&p, &crate::Declared::default(), &crate::Answers::new(), &[], false);
        assert!(inf.compose_yaml.as_deref().is_some_and(|y| y.contains("app.webapp.Dockerfile")));
        assert!(inf.files.contains_key("app.webapp.Dockerfile"));
        assert!(inf.facts.iter().any(|f| f.kind == "environment" && f.source == "module_targets"));
        let with_compose = Project { has_compose: true, ..p.clone() };
        assert!(
            crate::infer(&with_compose, &crate::Declared::default(), &crate::Answers::new(), &[], false)
                .compose_yaml
                .is_none()
        );
        std::fs::write(d.path().join("Dockerfile"), "FROM node\n").unwrap();
        let with_dockerfile = Project { root: d.path().to_path_buf(), ..p };
        assert!(
            crate::infer(&with_dockerfile, &crate::Declared::default(), &crate::Answers::new(), &[], false)
                .compose_yaml
                .is_none()
        );
    }

    #[test]
    fn a_runtime_without_a_port_check_is_not_synthesized() {
        let mut a = app();
        a.ecosystem = "go".into();
        assert!(synthesize(&Project { web_apps: vec![a], ..Default::default() }).is_none());
    }
}
