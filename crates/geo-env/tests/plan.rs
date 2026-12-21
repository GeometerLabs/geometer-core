//! Planning from Compose evidence: identities, recipes, translation rules.

use geo_contracts::*;
use std::path::PathBuf;

fn fx(name: &str) -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../qualification/applications/r3").join(name)
}

fn plan(name: &str) -> EnvironmentSpec {
    let root = fx(name);
    let g = geo_discover::discover(&root, &Default::default()).unwrap();
    geo_env::plan::plan(&root, &g).unwrap()
}

fn svc<'a>(s: &'a EnvironmentSpec, id: &str) -> &'a ServiceSpec {
    s.services.iter().find(|x| x.id.as_str() == id).unwrap_or_else(|| panic!("no service {id}"))
}

#[test]
fn shop_keeps_two_postgres_identities_and_translates_mounts() {
    let s = plan("shop");
    assert_eq!(s.source, "compose:compose.yaml");
    let (o, a) = (svc(&s, "orders-db"), svc(&s, "audit-db"));
    assert_eq!(
        (o.kind, o.recipe.as_ref().map(Id::as_str), o.version.as_str()),
        (ServiceKind::Recipe, Some("postgres"), "16")
    );
    assert_eq!(a.recipe.as_ref().map(Id::as_str), Some("postgres"));
    assert_ne!(
        o.env["POSTGRES_USER"], a.env["POSTGRES_USER"],
        "same type, different roles and credentials stay separate"
    );
    assert_eq!(
        o.copies,
        vec![CopySpec { source: "db/orders.sql".into(), target: "/docker-entrypoint-initdb.d/01-orders.sql".into() }]
    );
    assert!(o.facts.iter().any(|f| f.kind == "volume_ephemeral"));
    assert_eq!(o.reset, ResetMethod::TemplateRestore);
    assert_eq!(svc(&s, "cache").recipe.as_ref().map(Id::as_str), Some("redis"));
    assert_eq!(svc(&s, "broker").reset, ResetMethod::PurgeQueues);
    let api = svc(&s, "api");
    assert_eq!((api.kind, api.build_context.as_deref()), (ServiceKind::Application, Some("api")));
    assert!(api.facts.iter().any(|f| f.kind == "ports_not_published"));
    assert_eq!(api.healthcheck[0], "python");
    // Observation and scheduling are visibly unsupported until R4/R6.
    for sv in &s.services {
        assert!(
            sv.capabilities
                .iter()
                .any(|c| c.capability == Capability::Observe && c.status == CapabilityStatus::Unsupported)
        );
    }
    assert!(s.gaps.is_empty(), "{:?}", s.gaps);
    let order = geo_env::plan::start_order(&s);
    let pos = |n: &str| order.iter().position(|i| i.as_str() == n).unwrap();
    assert!(pos("api") > pos("orders-db"), "applications start after their dependencies");
}

#[test]
fn hostile_compose_is_refused_or_dropped_with_gaps() {
    let s = plan("compose-hostile");
    let db = svc(&s, "db");
    assert_eq!(db.kind, ServiceKind::Opaque, "a non-database image on 5432 must not get a database recipe");
    assert!(db.recipe.is_none());
    let app = svc(&s, "app");
    assert_eq!(app.copies, vec![CopySpec { source: "inside".into(), target: "/data".into() }]);
    let reasons: Vec<String> = s.gaps.iter().map(|g| format!("{} :: {}", g.subject, g.reason)).collect();
    let has = |needle: &str| reasons.iter().any(|r| r.contains(needle));
    assert!(has("docker.sock"), "{reasons:#?}");
    assert!(has("/etc"), "{reasons:#?}");
    assert!(has("app.privileged"));
    assert!(has("app.cap_add"));
    assert!(has("app.pid"));
    assert!(has("app.devices"));
    assert!(has("GEO_TEST_UNSET_VARIABLE"), "unresolved interpolation must be a gap: {reasons:#?}");
    assert!(has("app.PASSED_THROUGH"));
    assert!(has("db (nginx:alpine)"));
    assert!(!app.env.contains_key("PASSED_THROUGH"));
}

#[test]
fn shell_environment_never_enters_the_plan() {
    // SAFETY: tests in this binary do not read this variable concurrently.
    unsafe { std::env::set_var("GEO_TEST_UNSET_VARIABLE", "secret-from-shell") };
    let s = plan("compose-hostile");
    let bytes = s.encode();
    assert!(!String::from_utf8_lossy(&bytes).contains("secret-from-shell"));
    unsafe { std::env::remove_var("GEO_TEST_UNSET_VARIABLE") };
}

#[test]
fn inferred_plan_from_libraries_marks_versions_assumed() {
    let t = tempfile::tempdir().unwrap();
    std::fs::write(
        t.path().join("package.json"),
        r#"{"name":"x","dependencies":{"pg":"8","ioredis":"5"},"scripts":{"test":"node --test"}}"#,
    )
    .unwrap();
    std::fs::write(t.path().join(".env.example"), "DATABASE_URL=postgres://u:p@localhost:5432/app\n").unwrap();
    let g = geo_discover::discover(t.path(), &Default::default()).unwrap();
    let s = geo_env::plan::plan(t.path(), &g).unwrap();
    let ids: Vec<&str> = s.services.iter().map(|x| x.id.as_str()).collect();
    assert_eq!(ids, vec!["postgres", "redis"]);
    assert!(s.services.iter().all(|x| x.confidence == Confidence::Assumed));
    assert_eq!(s.gaps.iter().filter(|g| g.subject.ends_with("version")).count(), 2);
    let b = s.bindings.iter().find(|b| b.variable == "DATABASE_URL").unwrap();
    assert!(b.value.contains("@postgres:5432"), "{}", b.value);
    assert!(s.bindings.iter().any(|b| b.variable == "REDIS_URL"));
}

// Q49: project-declared credentials never enter the plan's recorded form.
#[test]
fn inline_credentials_become_references_outside_the_plan() {
    let root = fx("shop");
    let g = geo_discover::discover(&root, &Default::default()).unwrap();
    let p = geo_env::plan::plan_with_secrets(&root, &g).unwrap();
    let text = String::from_utf8(p.spec.encode()).unwrap();
    for leaked in ["shoppw", "auditpw"] {
        assert!(!text.contains(leaked), "plan contains {leaked}");
        assert!(!format!("{:?}", p.secrets).contains(leaked), "Debug prints secret values");
    }
    let o = svc(&p.spec, "orders-db");
    assert_eq!(o.env["POSTGRES_USER"], "shop");
    assert_eq!(o.env["POSTGRES_PASSWORD"], "${geo-secret:orders-db.POSTGRES_PASSWORD}");
    assert_eq!(svc(&p.spec, "broker").env["RABBITMQ_DEFAULT_PASS"], "${geo-secret:broker.RABBITMQ_DEFAULT_PASS}");
    assert_eq!(
        svc(&p.spec, "api").env["ORDERS_DB_URL"],
        "postgres://shop:${geo-secret:api.ORDERS_DB_URL.password}@orders-db:5432/shop"
    );
    assert_eq!(svc(&p.spec, "api").env["CACHE_URL"], "redis://cache:6379");
    assert_eq!(p.secrets.0["orders-db.POSTGRES_PASSWORD"], "shoppw");
    assert_eq!(p.secrets.0["api.ORDERS_DB_URL.password"], "shoppw");
    let r = p.spec.secrets.iter().find(|r| r.id.as_str() == "api.ORDERS_DB_URL.password").unwrap();
    assert_eq!(r.origin, SecretOrigin::ProjectConfig);
    assert!(r.location.contains("services.api.environment.ORDERS_DB_URL") && !r.location.contains("shoppw"));
    // Every reference in the plan has a value; resolving restores the original.
    for s in &p.spec.services {
        for v in s.env.values() {
            geo_contracts::redact::resolve(v, &p.secrets.0).unwrap();
        }
    }
    // The plain plan (for printing) is the same redacted spec.
    assert_eq!(geo_env::plan::plan(&root, &g).unwrap(), p.spec);
}

#[test]
fn credential_shaped_values_are_protected_whatever_their_name() {
    let t = tempfile::tempdir().unwrap();
    std::fs::write(
        t.path().join("compose.yaml"),
        "services:\n  worker:\n    image: alpine:3.20\n    environment:\n      PAYMENTS: sk_live_51Habc\n      MODE: test\n",
    )
    .unwrap();
    let g = geo_discover::discover(t.path(), &Default::default()).unwrap();
    let p = geo_env::plan::plan_with_secrets(t.path(), &g).unwrap();
    let w = svc(&p.spec, "worker");
    assert_eq!(w.env["PAYMENTS"], "${geo-secret:worker.PAYMENTS}");
    assert_eq!(w.env["MODE"], "test");
    assert!(!String::from_utf8(p.spec.encode()).unwrap().contains("sk_live"));
}

fn r4(name: &str) -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../qualification/applications/r4").join(name)
}

// Q50: static discovery of agents, MCP clients and endpoints; nothing started.
#[test]
fn agents_and_their_endpoints_are_discovered_statically() {
    let root = r4("refund-agent").canonicalize().unwrap();
    let g = geo_discover::discover(&root, &Default::default()).unwrap();
    let spec = geo_env::plan::plan(&root, &g).unwrap();
    assert_eq!(spec.tools.len(), 3);
    assert_eq!(spec.models.len(), 1);
    let d = geo_env::agents::discover(&root, &spec);
    let by: std::collections::BTreeMap<_, _> =
        d.agents.iter().map(|a| (a.service.as_ref().unwrap().to_string(), a)).collect();
    let ts = by["agent-ts"];
    assert_eq!(ts.ecosystem, Ecosystem::Javascript);
    assert!(ts.mcp_clients.contains(&"@modelcontextprotocol/sdk".to_string()), "{:?}", ts.mcp_clients);
    assert!(ts.model_clients.contains(&"http:chat-completions".to_string()));
    let py = by["agent-py"];
    assert_eq!(py.ecosystem, Ecosystem::Python);
    assert_eq!(py.mcp_clients, ["jsonrpc:mcp"]);
    for a in [ts, py] {
        assert_eq!(a.tools.iter().map(Id::as_str).collect::<Vec<_>>(), ["mail", "payments"]);
        assert_eq!(a.models.iter().map(Id::as_str).collect::<Vec<_>>(), ["model"]);
    }
    assert!(d.undeclared_endpoints.is_empty() && d.gaps.is_empty(), "{:?}", d.gaps);

    // Negative control: an ordinary service application is not an agent.
    let shop = r4("shop").canonicalize().unwrap();
    let g = geo_discover::discover(&shop, &Default::default()).unwrap();
    assert!(geo_env::agents::discover(&shop, &geo_env::plan::plan(&shop, &g).unwrap()).agents.is_empty());
}

// A pin that excludes versions (`litellm!=1.82.7,>=1.70`) still names the client.
#[test]
fn a_manifest_line_with_an_exclusion_pin_names_the_model_client() {
    let t = tempfile::tempdir().unwrap();
    std::fs::write(
        t.path().join("pyproject.toml"),
        "[project]\nname = \"bot\"\ndependencies = [\n    \"litellm!=1.82.7,>=1.70.0,<2\",\n]\n",
    )
    .unwrap();
    std::fs::write(t.path().join("Dockerfile"), "FROM python:3.12\nCOPY . /app\n").unwrap();
    std::fs::write(t.path().join("compose.yaml"), "services:\n  bot:\n    build: .\n").unwrap();
    let g = geo_discover::discover(t.path(), &Default::default()).unwrap();
    let spec = geo_env::plan::plan(t.path(), &g).unwrap();
    let d = geo_env::agents::discover(t.path(), &spec);
    assert_eq!(d.agents.len(), 1, "{:?}", d.gaps);
    assert_eq!(d.agents[0].model_clients, ["litellm"]);
}

#[test]
fn undeclared_and_tls_endpoints_and_stdio_mcp_servers_are_gaps() {
    let t = tempfile::tempdir().unwrap();
    std::fs::create_dir_all(t.path().join("bot")).unwrap();
    std::fs::write(t.path().join("bot/package.json"), r#"{"name":"bot","dependencies":{"openai":"4.0.0"}}"#).unwrap();
    std::fs::write(t.path().join("bot/index.js"), "import OpenAI from \"openai\";\n").unwrap();
    std::fs::write(t.path().join("bot/Dockerfile"), "FROM node:22-alpine\nCOPY . /app\n").unwrap();
    std::fs::write(
        t.path().join("compose.yaml"),
        "services:\n  bot:\n    build: ./bot\n    environment:\n      OPENAI_BASE_URL: https://api.openai.com/v1\n      CRM_URL: http://crm.internal.example/api\n",
    )
    .unwrap();
    std::fs::write(
        t.path().join(".mcp.json"),
        r#"{"mcpServers":{"files":{"command":"npx","args":["x"]},"docs":{"url":"http://docs.example/mcp"}}}"#,
    )
    .unwrap();
    let g = geo_discover::discover(t.path(), &Default::default()).unwrap();
    let spec = geo_env::plan::plan(t.path(), &g).unwrap();
    let d = geo_env::agents::discover(&t.path().canonicalize().unwrap(), &spec);
    assert_eq!(d.agents.len(), 1);
    assert_eq!(d.agents[0].model_clients, ["openai"]);
    assert_eq!(d.undeclared_endpoints, ["api.openai.com", "crm.internal.example"]);
    let reasons: Vec<&str> = d.gaps.iter().map(|g| g.reason.as_str()).collect();
    assert!(reasons.iter().any(|r| r.contains("TLS")), "{reasons:?}");
    assert!(reasons.iter().any(|r| r.contains("stdio")), "{reasons:?}");
    assert_eq!(d.mcp_servers.len(), 2);
}

// Declarations kept outside a project Geometer must not modify: their Compose
// file is the model (the project is its project directory), a Dockerfile the
// project lacks comes from the declarations, and nothing else widens.
#[test]
fn external_declarations_plan_an_unmodified_project() {
    let t = tempfile::tempdir().unwrap();
    let (proj, decl) = (t.path().join("proj"), t.path().join("decl"));
    std::fs::create_dir_all(proj.join("src")).unwrap();
    std::fs::create_dir_all(&decl).unwrap();
    std::fs::write(proj.join("src/agent.py"), "import openai\n").unwrap();
    std::fs::write(proj.join("Own.Dockerfile"), "FROM alpine:3.20\n").unwrap();
    // The project's own Compose file is not used when the declarations have one.
    std::fs::write(proj.join("compose.yaml"), "services:\n  other:\n    image: alpine:3.20\n").unwrap();
    std::fs::write(decl.join("agent.Dockerfile"), "FROM python:3.12-slim\n").unwrap();
    std::fs::write(t.path().join("outside.Dockerfile"), "FROM alpine:3.20\n").unwrap();
    std::fs::write(
        decl.join("compose.yaml"),
        "services:\n  agent:\n    build: {context: ., dockerfile: agent.Dockerfile}\n    environment:\n      \
         OPENAI_BASE_URL: http://model.example/v1\n  own:\n    build: {context: ., dockerfile: Own.Dockerfile}\n  \
         escape:\n    build: {context: ., dockerfile: ../outside.Dockerfile}\n",
    )
    .unwrap();
    std::fs::write(decl.join("tools.toml"), "[[model]]\nid = \"model\"\nhosts = [\"model.example\"]\n").unwrap();
    let g = geo_discover::discover(&proj, &Default::default()).unwrap();
    let p = geo_env::plan::plan_with_declarations(&proj, &g, Some(&decl)).unwrap();
    let names: Vec<&str> = p.spec.services.iter().map(|s| s.id.as_str()).collect();
    assert_eq!(names, ["agent", "escape", "own"], "the declarations' Compose file replaces the project's");
    let agent = svc(&p.spec, "agent");
    let decl_df = decl.canonicalize().unwrap().join("agent.Dockerfile");
    assert_eq!(agent.build_context.as_deref(), Some("."), "the project is the build context");
    assert_eq!(agent.build_dockerfile.as_deref(), Some(decl_df.to_str().unwrap()));
    assert!(agent.facts.iter().any(|f| f.kind == "dockerfile_from_declarations"));
    assert_eq!(svc(&p.spec, "own").build_dockerfile.as_deref(), Some("Own.Dockerfile"), "the project's file wins");
    let esc = svc(&p.spec, "escape");
    assert_eq!(esc.build_dockerfile.as_deref(), Some("../outside.Dockerfile"), "a path leaving the declarations");
    assert!(!esc.facts.iter().any(|f| f.kind == "dockerfile_from_declarations"));
    assert_eq!(p.spec.models.len(), 1, "tools.toml is read from the declarations");
    assert!(!proj.join(".geometer").exists(), "the project is not written");
    // Without declarations nothing changes: the project's own Compose file.
    let own = geo_env::plan::plan_with_secrets(&proj, &g).unwrap();
    assert_eq!(own.spec.services.iter().map(|s| s.id.as_str()).collect::<Vec<_>>(), ["other"]);
    assert!(own.spec.models.is_empty());
    assert_eq!(geo_env::plan::plan_with_declarations(&proj, &g, None).unwrap().spec, own.spec);
}
