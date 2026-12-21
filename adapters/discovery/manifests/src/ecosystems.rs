//! Per-ecosystem manifest readers. Each reader claims module directories,
//! derives the toolchain image from declared versions (defaults are recorded
//! as `assumed`), and emits install/build/test/launch targets with the facts
//! that justify them. Report specs tell the host how to import results:
//! `junit:<abs path>`, `junit-glob:<glob>`, `go-json:stdout`,
//! `libtest:stdout`, `unittest:stderr`, `jest-summary:stdout`, `trx:<path>`
//! or `exit`.

use crate::util::{line_of, lower_bound, upper_bound};
use crate::{ANALYZER, Ctx};
use geo_contracts::*;
use std::path::{Path, PathBuf};

const OUT: &str = "/geo/out";

fn s(v: &[&str]) -> Vec<String> {
    v.iter().map(|x| x.to_string()).collect()
}

fn slug(id: &Id) -> String {
    id.as_str().replace([':', '/', '#', '@', '+'], "_")
}

fn dir_of(p: &Path) -> String {
    let d = p.parent().map(|d| d.to_string_lossy().replace('\\', "/")).unwrap_or_default();
    if d.is_empty() { ".".into() } else { d }
}

fn read(ctx: &Ctx, rel: &str) -> Option<String> {
    std::fs::read_to_string(ctx.root.join(rel)).ok()
}

fn claimed(ctx: &Ctx, dir: &str) -> bool {
    let p = PathBuf::from(dir);
    ctx.claimed.iter().any(|c| p == *c || (c.as_os_str() != "." && p.starts_with(c)))
}

fn exact_claimed(ctx: &Ctx, dir: &str) -> bool {
    ctx.claimed.iter().any(|c| c == &PathBuf::from(dir))
}

/// Choose a version from `supported` (ascending) satisfying the declared
/// lower/upper bounds: the lowest supported version at or above the lower
/// bound, since that is the oldest runtime the project declares it supports.
fn choose(supported: &[(u32, u32)], spec: &str) -> Option<(u32, u32)> {
    let lo = lower_bound(spec)?;
    let hi = upper_bound(spec);
    supported.iter().copied().find(|v| *v >= lo && hi.is_none_or(|h| *v < h)).or_else(|| {
        // Declared lower bound is newer than every supported image: take the newest.
        if supported.last().is_some_and(|l| *l < lo) { supported.last().copied() } else { None }
    })
}

fn toolchain(
    runtime: &str,
    version: String,
    image: String,
    confidence: Confidence,
    source: Option<SourceSpan>,
) -> Toolchain {
    Toolchain { runtime: runtime.into(), version, image, confidence, source }
}

// ------------------------------------------------------------ explicit

/// `geometer.toml` at the root: explicit targets for anything discovery
/// cannot infer (the generic executable path).
pub fn explicit(ctx: &mut Ctx) -> anyhow::Result<()> {
    let Some(text) = read(ctx, "geometer.toml") else { return Ok(()) };
    let doc: toml::Table = match text.parse() {
        Ok(d) => d,
        Err(e) => {
            let m = Ctx::id("generic:.");
            ctx.gap(&m, Capability::Discover, "geometer.toml", format!("unparsable: {e}"), true);
            return Ok(());
        }
    };
    let image = doc.get("image").and_then(|v| v.as_str()).unwrap_or("debian:bookworm-slim").to_string();
    let m = Ctx::id("generic:.");
    let mut n = 0;
    for t in doc.get("target").and_then(|v| v.as_array()).cloned().unwrap_or_default() {
        let kind = t.get("kind").and_then(|k| k.as_str()).and_then(TargetKind::parse);
        let cmd: Option<Vec<String>> = t
            .get("command")
            .and_then(|c| c.as_array())
            .map(|a| a.iter().filter_map(|x| x.as_str().map(String::from)).collect());
        match (kind, cmd) {
            (Some(kind), Some(cmd)) if !cmd.is_empty() => {
                n += 1;
                let cwd = t.get("cwd").and_then(|c| c.as_str()).unwrap_or(".").to_string();
                let reports = t
                    .get("reports")
                    .and_then(|r| r.as_array())
                    .map(|a| a.iter().filter_map(|x| x.as_str().map(String::from)).collect())
                    .unwrap_or_else(|| vec!["exit".into()]);
                let needs = if kind == TargetKind::Install { vec!["network:prepare".into()] } else { vec![] };
                let f = Ctx::fact(
                    "explicit_target",
                    format!("{} {:?}", kind.as_str(), cmd),
                    "geometer.toml",
                    line_of(&text, "[[target]]"),
                    Confidence::Certain,
                );
                ctx.target(&m, kind, "explicit", cmd, &cwd, reports, needs, vec![f]);
            }
            _ => ctx.gap(
                &m,
                Capability::Discover,
                "geometer.toml target",
                "each [[target]] needs kind (install|build|test|launch|fuzz) and a non-empty command list",
                true,
            ),
        }
    }
    if n > 0 {
        ctx.modules.push(Module {
            id: m,
            path: ".".into(),
            ecosystem: Ecosystem::Generic,
            manifests: s(&["geometer.toml"]),
            toolchain: toolchain(
                "generic",
                "declared".into(),
                image,
                Confidence::Certain,
                Some(SourceSpan { path: "geometer.toml".into(), line: line_of(&text, "image") }),
            ),
            facts: vec![Ctx::fact(
                "explicit_project",
                format!("{n} explicit target(s)"),
                "geometer.toml",
                None,
                Confidence::Certain,
            )],
        });
    }
    Ok(())
}

// ---------------------------------------------------------- javascript

const NODE_SUPPORTED: &[(u32, u32)] = &[(18, 0), (20, 0), (22, 0), (24, 0)];
const NPM_DEFAULT_TEST: &str = "echo \"Error: no test specified\" && exit 1";

fn node_toolchain(ctx: &Ctx, dir: &str, pkg: &serde_json::Value, pkg_rel: &str, pkg_text: &str) -> Toolchain {
    for (f, d) in [(".nvmrc", dir), (".node-version", dir), (".nvmrc", "."), (".node-version", ".")] {
        let rel = if d == "." { f.to_string() } else { format!("{d}/{f}") };
        if let Some(t) = read(ctx, &rel) {
            let t = t.trim();
            if let Some(v) = choose(NODE_SUPPORTED, t).or_else(|| lower_bound(t)) {
                return toolchain(
                    "node",
                    v.0.to_string(),
                    format!("node:{}-bookworm-slim", v.0),
                    Confidence::Certain,
                    Some(SourceSpan { path: rel, line: Some(1) }),
                );
            }
        }
    }
    if let Some(spec) = pkg.pointer("/engines/node").and_then(|v| v.as_str())
        && let Some(v) = choose(NODE_SUPPORTED, spec)
    {
        return toolchain(
            "node",
            v.0.to_string(),
            format!("node:{}-bookworm-slim", v.0),
            Confidence::Likely,
            Some(SourceSpan { path: pkg_rel.into(), line: line_of(pkg_text, "\"node\"") }),
        );
    }
    toolchain("node", "22".into(), "node:22-bookworm-slim".into(), Confidence::Assumed, None)
}

fn js_package_manager(
    ctx: &mut Ctx,
    module: &Id,
    dir: &str,
    pkg: &serde_json::Value,
    pkg_rel: &str,
    pkg_text: &str,
) -> Option<(String, Fact)> {
    if let Some(pm) = pkg.get("packageManager").and_then(|v| v.as_str()) {
        let name = pm.split('@').next().unwrap_or(pm).to_string();
        return Some((
            name,
            Ctx::fact("package_manager", pm, pkg_rel, line_of(pkg_text, "packageManager"), Confidence::Certain),
        ));
    }
    let locks: Vec<(&str, &str)> = [
        ("package-lock.json", "npm"),
        ("npm-shrinkwrap.json", "npm"),
        ("pnpm-lock.yaml", "pnpm"),
        ("yarn.lock", "yarn"),
        ("bun.lockb", "bun"),
        ("bun.lock", "bun"),
    ]
    .into_iter()
    .filter(|(f, _)| ctx.has(dir, f))
    .collect();
    let mut pms: Vec<&str> = locks.iter().map(|l| l.1).collect();
    pms.dedup();
    match pms.len() {
        0 => {
            Some(("npm".into(), Ctx::fact("package_manager", "npm (no lockfile)", pkg_rel, None, Confidence::Assumed)))
        }
        1 => {
            let lf = if dir == "." { locks[0].0.to_string() } else { format!("{dir}/{}", locks[0].0) };
            Some((pms[0].into(), Ctx::fact("package_manager", pms[0], &lf, None, Confidence::Certain)))
        }
        _ => {
            if let Some(d) = ctx.decision(module, "package manager").cloned() {
                return Some((
                    d.clone(),
                    Ctx::fact(
                        "package_manager",
                        format!("{d} (remembered decision)"),
                        pkg_rel,
                        None,
                        Confidence::Certain,
                    ),
                ));
            }
            if let Some((pm, why)) = js_tie_break(ctx, dir, pkg, &pms, &locks) {
                return Some((
                    pm.to_string(),
                    Ctx::fact("package_manager", format!("{pm} (because {why})"), pkg_rel, None, Confidence::Likely),
                ));
            }
            ctx.ambiguity(
                module,
                "package manager",
                pms.iter().map(|p| p.to_string()).collect(),
                format!("lockfiles for {} in {dir}", pms.join(" and ")),
            );
            None
        }
    }
}

/// Two package managers have lock files and `packageManager` says nothing: the module's own scripts, then the
/// README's install line, then a lock file that is clearly newer (more than a day) settle it. A fresh checkout
/// gives every file the same time, so equal times settle nothing. Returns the choice and the reason in plain words.
fn js_tie_break(
    ctx: &Ctx,
    dir: &str,
    pkg: &serde_json::Value,
    pms: &[&str],
    locks: &[(&str, &str)],
) -> Option<(&'static str, String)> {
    const KNOWN: [&str; 4] = ["npm", "pnpm", "yarn", "bun"];
    let name = if dir == "." { "this project".to_string() } else { dir.rsplit('/').next().unwrap_or(dir).to_string() };
    let only = |hits: Vec<&'static str>| -> Option<&'static str> {
        let mut h: Vec<&'static str> = hits.into_iter().filter(|h| pms.contains(h)).collect();
        h.sort();
        h.dedup();
        (h.len() == 1).then(|| h[0])
    };
    let calls = |text: &str, install_only: bool| -> Vec<&'static str> {
        let mut out = vec![];
        for tok in text.split(|c: char| !(c.is_alphanumeric() || c == '-' || c == '_')).collect::<Vec<_>>().windows(2) {
            let (a, b) = (tok[0], tok[1]);
            let pm = match a {
                "npx" if !install_only => "npm",
                x => match KNOWN.iter().find(|k| **k == x) {
                    Some(k) => *k,
                    None => continue,
                },
            };
            if install_only && !matches!(b, "install" | "i" | "ci" | "add") {
                continue;
            }
            out.push(pm);
        }
        out
    };
    let scripts: String = pkg
        .get("scripts")
        .and_then(|s| s.as_object())
        .map(|o| o.values().filter_map(|v| v.as_str()).collect::<Vec<_>>().join("\n"))
        .unwrap_or_default();
    if let Some(pm) = only(calls(&scripts, false)) {
        return Some((pm, format!("{name}'s scripts call {pm}")));
    }
    for readme in ["README.md", "readme.md", "README"] {
        let dir_readme = if dir == "." { readme.to_string() } else { format!("{dir}/{readme}") };
        if let Some(t) = read(ctx, &dir_readme).or_else(|| if dir == "." { None } else { read(ctx, readme) })
            && let Some(pm) = only(calls(&t, true))
        {
            return Some((pm, format!("the README installs with {pm}")));
        }
    }
    let age = |f: &str| {
        let path = if dir == "." { ctx.root.join(f) } else { ctx.root.join(dir).join(f) };
        std::fs::metadata(path).and_then(|m| m.modified()).ok()
    };
    let mut times: Vec<(std::time::SystemTime, &str)> =
        locks.iter().filter_map(|(f, pm)| Some((age(f)?, *pm))).collect();
    times.sort();
    if let [.., (prev, prev_pm), (newest, pm)] = times.as_slice()
        && prev_pm != pm
        && newest.duration_since(*prev).is_ok_and(|d| d > std::time::Duration::from_secs(86_400))
    {
        let pm: &'static str = KNOWN.iter().find(|k| **k == *pm)?;
        return Some((pm, format!("its {pm} lock file is the newer one")));
    }
    None
}

fn expand_workspaces(ctx: &Ctx, dir: &str, pkg: &serde_json::Value) -> Vec<String> {
    let pats: Vec<String> = match pkg.get("workspaces") {
        Some(serde_json::Value::Array(a)) => a.iter().filter_map(|x| x.as_str().map(String::from)).collect(),
        Some(serde_json::Value::Object(o)) => o
            .get("packages")
            .and_then(|p| p.as_array())
            .map(|a| a.iter().filter_map(|x| x.as_str().map(String::from)).collect())
            .unwrap_or_default(),
        _ => vec![],
    };
    let base = if dir == "." { ctx.root.to_path_buf() } else { ctx.root.join(dir) };
    let mut out = Vec::new();
    for p in pats {
        let p = p.trim_start_matches("./").to_string();
        if let Some(prefix) = p.strip_suffix("/**").or_else(|| p.strip_suffix("/*")) {
            if let Ok(rd) = std::fs::read_dir(base.join(prefix)) {
                let mut v: Vec<_> =
                    rd.filter_map(|e| e.ok()).filter(|e| e.path().join("package.json").is_file()).collect();
                v.sort_by_key(|e| e.file_name());
                for e in v {
                    out.push(ctx.rel(&e.path()));
                }
            }
        } else if base.join(&p).join("package.json").is_file() {
            out.push(ctx.rel(&base.join(&p)));
        }
    }
    out
}

pub fn javascript(ctx: &mut Ctx, manifests: &[PathBuf]) -> anyhow::Result<()> {
    let mut pkgs: Vec<&PathBuf> =
        manifests.iter().filter(|p| p.file_name().is_some_and(|n| n == "package.json")).collect();
    pkgs.sort_by_key(|p| (p.components().count(), p.to_path_buf()));
    for p in pkgs {
        let dir = dir_of(p);
        if exact_claimed(ctx, &dir)
            && !ctx.modules.iter().any(|m| m.path == dir && m.ecosystem == Ecosystem::Javascript)
        {
            // Workspace member: handled by its root below.
        }
        if ctx.modules.iter().any(|m| m.ecosystem == Ecosystem::Javascript && m.path == dir) {
            continue;
        }
        let rel = p.to_string_lossy().replace('\\', "/");
        let text = read(ctx, &rel).unwrap_or_default();
        let module = Ctx::module_id(Ecosystem::Javascript, &dir);
        let pkg: serde_json::Value = match serde_json::from_str(&text) {
            Ok(v) => v,
            Err(e) => {
                ctx.gap(&module, Capability::Discover, "package.json", format!("unparsable: {e}"), true);
                continue;
            }
        };
        // Nested package.json inside another JS module that is not a workspace
        // member (fixtures, examples) is still a module of its own.
        let tc = node_toolchain(ctx, &dir, &pkg, &rel, &text);
        let Some((pm, pm_fact)) = js_package_manager(ctx, &module, &dir, &pkg, &rel, &text) else {
            ctx.modules.push(Module {
                id: module.clone(),
                path: dir.clone(),
                ecosystem: Ecosystem::Javascript,
                manifests: vec![rel.clone()],
                toolchain: tc,
                facts: vec![],
            });
            ctx.gap(
                &module,
                Capability::Execute,
                "install/test",
                "blocked until the package-manager ambiguity is decided",
                true,
            );
            continue;
        };
        let members = expand_workspaces(ctx, &dir, &pkg);
        let install_cmd = match pm.as_str() {
            "pnpm" => s(&["corepack", "pnpm", "install", "--frozen-lockfile"]),
            "yarn" => s(&["corepack", "yarn", "install", "--immutable"]),
            "bun" => s(&["npx", "--yes", "bun", "install", "--frozen-lockfile"]),
            _ if ctx.has(&dir, "package-lock.json") || ctx.has(&dir, "npm-shrinkwrap.json") => {
                s(&["npm", "ci", "--no-audit", "--no-fund"])
            }
            _ => s(&["npm", "install", "--no-audit", "--no-fund"]),
        };
        let has_deps = ["dependencies", "devDependencies", "optionalDependencies"]
            .iter()
            .any(|k| pkg.get(*k).and_then(|d| d.as_object()).is_some_and(|o| !o.is_empty()));
        let mut facts = vec![pm_fact.clone()];
        if !members.is_empty() {
            facts.push(Ctx::fact(
                "workspaces",
                members.join(", "),
                &rel,
                line_of(&text, "\"workspaces\""),
                Confidence::Certain,
            ));
        }
        ctx.modules.push(Module {
            id: module.clone(),
            path: dir.clone(),
            ecosystem: Ecosystem::Javascript,
            manifests: vec![rel.clone()],
            toolchain: tc.clone(),
            facts,
        });
        // Corepack-managed package managers download themselves on first use,
        // so they need the prepare phase even without dependencies.
        let corepack = matches!(pm.as_str(), "pnpm" | "yarn");
        if has_deps || !members.is_empty() || corepack {
            let mut facts = vec![pm_fact.clone()];
            if corepack && !has_deps {
                facts.push(Ctx::fact(
                    "package_manager_download",
                    format!("{pm} is fetched by corepack during the network phase"),
                    &rel,
                    None,
                    Confidence::Certain,
                ));
            }
            ctx.target(
                &module,
                TargetKind::Install,
                &pm,
                install_cmd,
                &dir,
                vec!["exit".into()],
                s(&["network:prepare"]),
                facts,
            );
        }
        js_targets(ctx, &module, &dir, &pkg, &rel, &text, &pm);
        for mdir in members {
            ctx.claimed.push(PathBuf::from(&mdir));
            let mrel = format!("{mdir}/package.json");
            let mtext = read(ctx, &mrel).unwrap_or_default();
            let mid = Ctx::module_id(Ecosystem::Javascript, &mdir);
            let Ok(mpkg) = serde_json::from_str::<serde_json::Value>(&mtext) else {
                ctx.gap(&mid, Capability::Discover, "package.json", "unparsable workspace member manifest", true);
                continue;
            };
            ctx.modules.push(Module {
                id: mid.clone(),
                path: mdir.clone(),
                ecosystem: Ecosystem::Javascript,
                manifests: vec![mrel.clone()],
                toolchain: tc.clone(),
                facts: vec![Ctx::fact(
                    "workspace_member",
                    format!("member of {module}"),
                    &rel,
                    line_of(&text, "\"workspaces\""),
                    Confidence::Certain,
                )],
            });
            js_targets(ctx, &mid, &mdir, &mpkg, &mrel, &mtext, &pm);
        }
    }
    Ok(())
}

#[allow(clippy::too_many_arguments)]
/// `npm test` for the "test" script, `npm run <name>` otherwise.
fn js_script(pm: &str, name: &str) -> Vec<String> {
    let mut v = if pm == "npm" { vec!["npm".to_string()] } else { vec!["corepack".to_string(), pm.to_string()] };
    if name != "test" && name != "start" {
        v.push("run".into());
    }
    v.push(name.into());
    v
}

#[allow(clippy::too_many_arguments)]
fn js_test_target(ctx: &mut Ctx, module: &Id, dir: &str, name: &str, t: &str, rel: &str, text: &str, pm: &str) {
    let base = format!(
        "{OUT}/{}{}",
        slug(module),
        if name == "test" { String::new() } else { format!(".{}", name.replace(':', "_")) }
    );
    let out = format!("{base}.junit.xml");
    let key = format!("\"{name}\"");
    let f = Ctx::fact("test_script", format!("{name}: {t}"), rel, line_of(text, &key), Confidence::Certain);
    let (cmd, reports, runner_name) = if t.contains("node --test") || t.contains("node:test") {
        let mut c = s(&["env", &format!("NODE_OPTIONS=--test-reporter=junit --test-reporter-destination={out}")]);
        c.extend(js_script(pm, name));
        (c, vec![format!("junit:{out}")], "node:test")
    } else if t.contains("vitest") {
        let mut c = js_script(pm, name);
        c.extend(s(&["--", "--run", "--reporter=default", "--reporter=junit", &format!("--outputFile.junit={out}")]));
        (c, vec![format!("junit:{out}")], "vitest")
    } else if t.contains("mocha") {
        let mut c = js_script(pm, name);
        c.extend(s(&["--", "--reporter", "xunit", "--reporter-option", &format!("output={out}")]));
        (c, vec![format!("junit:{out}")], "mocha")
    } else if t.contains("jest") {
        // Jest's built-in JSON results: per-test outcomes without adding a dependency.
        let json = format!("{base}.jest.json");
        let mut c = js_script(pm, name);
        c.extend(s(&["--", "--json", &format!("--outputFile={json}")]));
        (c, vec![format!("jest-json:{json}")], "jest")
    } else {
        (js_script(pm, name), s(&["exit"]), "unknown")
    };
    let facts = vec![
        f,
        Ctx::fact(
            "test_runner",
            runner_name,
            rel,
            line_of(text, &key),
            if runner_name == "unknown" { Confidence::Assumed } else { Confidence::Likely },
        ),
    ];
    if runner_name == "unknown" {
        ctx.gap(
            module,
            Capability::Execute,
            &format!("per-test results ({name})"),
            "unknown runner: only the exit status is imported (no reporter injection without adding a dependency)",
            false,
        );
    }
    ctx.target(module, TargetKind::Test, pm, cmd, dir, reports, vec![], facts);
}

/// An editable install, and a plain one when the project's build backend has no editable hook (an old
/// `poetry.masonry.api`, a setuptools before PEP 660): the tests then run against the installed copy.
fn editable_or_plain(target: &str) -> String {
    format!("{{ python -m pip install -q -e {target} || python -m pip install -q {target}; }}")
}

/// Prisma: client generation (prepare phase), migrations (`migrate deploy`
/// only: never `migrate dev`/`reset`, which create migrations or drop data)
/// and the declared seed, all run by the project's own Prisma CLI.
fn js_prisma(ctx: &mut Ctx, module: &Id, dir: &str, pkg: &serde_json::Value, rel: &str, text: &str, pm: &str) {
    let has =
        |k: &str| ["dependencies", "devDependencies"].iter().any(|d| pkg.get(*d).and_then(|x| x.get(k)).is_some());
    if !has("prisma") && !has("@prisma/client") {
        return;
    }
    let p = |f: &str| if dir == "." { f.to_string() } else { format!("{dir}/{f}") };
    let config = read(ctx, &p("prisma.config.ts")).unwrap_or_default();
    let schema_rel = config
        .lines()
        .find_map(|l| l.trim().strip_prefix("schema:").map(|v| v.trim().trim_matches([',', '\'', '"']).to_string()))
        .or_else(|| pkg.pointer("/prisma/schema").and_then(|v| v.as_str()).map(String::from))
        .unwrap_or_else(|| "prisma/schema.prisma".into());
    let Some(schema) = read(ctx, &p(&schema_rel)) else {
        ctx.gap(
            module,
            Capability::Environment,
            "prisma schema",
            format!("prisma is a dependency but {schema_rel} was not found"),
            true,
        );
        return;
    };
    let provider = schema
        .split("datasource")
        .nth(1)
        .and_then(|d| {
            d.lines().find_map(|l| {
                l.trim()
                    .strip_prefix("provider")
                    .map(|v| v.trim_start_matches([' ', '=']).trim_matches('"').to_string())
            })
        })
        .unwrap_or_default();
    let service = match provider.as_str() {
        "postgresql" | "postgres" => Some("postgres"),
        "mysql" => Some("mysql"),
        "sqlite" => None,
        other => {
            ctx.gap(
                module,
                Capability::Environment,
                "prisma datasource",
                format!("datasource provider {other:?} has no recipe"),
                true,
            );
            None
        }
    };
    let sfact = Ctx::fact(
        "prisma_schema",
        format!("{schema_rel} (provider {provider})"),
        &p(&schema_rel),
        line_of(&schema, "provider"),
        Confidence::Certain,
    );
    let npx = |args: &[&str]| {
        let mut v = s(&["npx", "--no-install", "prisma"]);
        v.extend(s(args));
        v
    };
    // Generation: the project's own script when it has one (it may post-process the client).
    let gen_script = pkg.get("scripts").and_then(|x| x.as_object()).and_then(|o| {
        o.iter()
            .find(|(k, v)| k.contains("generate") && v.as_str().is_some_and(|c| c.contains("prisma generate")))
            .map(|(k, _)| k.clone())
    });
    let gen_cmd = match &gen_script {
        Some(k) => js_script(pm, k),
        None => npx(&["generate", "--schema", &schema_rel]),
    };
    // Prisma's engines look for OpenSSL with `openssl version` and load the library that matches (and `generate`
    // downloads the engine for what it found). A slim image (`node:22-bookworm-slim`) has no `openssl`, so Prisma 4
    // assumes 1.1.x and its migration engine cannot start. The prepare phase has the network: install OpenSSL first
    // when it is missing (a Debian, then an Alpine package).
    ctx.target(
        module,
        TargetKind::Generate,
        "openssl",
        s(&[
            "sh",
            "-c",
            "command -v openssl >/dev/null 2>&1 || { apt-get update -qq && apt-get install -y -qq --no-install-recommends openssl; } >/dev/null 2>&1 || { apk add --no-cache openssl; } >/dev/null 2>&1 || true",
        ]),
        dir,
        s(&["exit"]),
        s(&["network:prepare"]),
        vec![Ctx::fact("prisma_openssl", "prisma needs OpenSSL, which slim images lack", &p(&schema_rel), None, Confidence::Likely)],
    );
    ctx.target(
        module,
        TargetKind::Generate,
        "prisma",
        gen_cmd,
        dir,
        s(&["exit"]),
        s(&["network:prepare"]),
        vec![sfact.clone()],
    );
    let needs: Vec<String> = service.map(|x| vec![format!("service:{x}")]).unwrap_or_default();
    let schema_dir =
        std::path::Path::new(&schema_rel).parent().map(|x| x.to_string_lossy().to_string()).unwrap_or_default();
    let mig_dir = config
        .lines()
        .find_map(|l| l.trim().strip_prefix("path:").map(|v| v.trim().trim_matches([',', '\'', '"']).to_string()))
        .unwrap_or_else(
            || if schema_dir.is_empty() { "migrations".into() } else { format!("{schema_dir}/migrations") },
        );
    let has_migrations = std::fs::read_dir(ctx.root.join(p(&mig_dir)))
        .map(|rd| rd.filter_map(|e| e.ok()).any(|e| e.path().is_dir()))
        .unwrap_or(false);
    if has_migrations {
        ctx.target(
            module,
            TargetKind::Migrate,
            "prisma",
            npx(&["migrate", "deploy", "--schema", &schema_rel]),
            dir,
            s(&["exit"]),
            needs.clone(),
            vec![Ctx::fact(
                "migrations",
                format!("{mig_dir} (applied with migrate deploy)"),
                &p(&mig_dir),
                None,
                Confidence::Certain,
            )],
        );
    } else if service.is_some() {
        ctx.gap(module, Capability::Environment, "database schema", "no Prisma migrations directory: the schema is not applied automatically (db push would bypass the project's migration history)", true);
    }
    if let Some(seed) = pkg.pointer("/prisma/seed").and_then(|v| v.as_str()).or_else(|| {
        config.lines().find_map(|l| l.trim().strip_prefix("seed:").map(|v| v.trim().trim_matches([',', '\'', '"'])))
    }) {
        ctx.target(
            module,
            TargetKind::Seed,
            "prisma",
            npx(&["db", "seed"]),
            dir,
            s(&["exit"]),
            needs,
            vec![Ctx::fact("seed", seed, rel, line_of(text, "\"seed\""), Confidence::Certain)],
        );
    }
}

fn js_targets(ctx: &mut Ctx, module: &Id, dir: &str, pkg: &serde_json::Value, rel: &str, text: &str, pm: &str) {
    let runner = |cmd: &str| {
        if pm == "npm" {
            vec!["npm".to_string(), cmd.into()]
        } else {
            vec!["corepack".to_string(), pm.into(), cmd.into()]
        }
    };
    let script = pkg.pointer("/scripts/test").and_then(|v| v.as_str()).map(str::trim);
    match script {
        Some(t) if !t.is_empty() && t != NPM_DEFAULT_TEST => js_test_target(ctx, module, dir, "test", t, rel, text, pm),
        _ => {
            let has_ws = pkg.get("workspaces").is_some();
            if !has_ws {
                ctx.gap(
                    module,
                    Capability::Execute,
                    "tests",
                    "no test script; workload generation (R5) is the path for untested code",
                    false,
                );
            }
        }
    }
    // Suites a project keeps apart from its unit tests (they often need services).
    for name in ["test:e2e", "test:integration"] {
        if let Some(t) = pkg.pointer(&format!("/scripts/{}", name.replace('/', "~1"))).and_then(|v| v.as_str()) {
            js_test_target(ctx, module, dir, name, t.trim(), rel, text, pm);
        }
    }
    js_prisma(ctx, module, dir, pkg, rel, text, pm);
    if let Some(start) = pkg.pointer("/scripts/start").and_then(|v| v.as_str()) {
        let f = Ctx::fact("start_script", start, rel, line_of(text, "\"start\""), Confidence::Certain);
        ctx.target(module, TargetKind::Launch, pm, runner("start"), dir, s(&["exit"]), vec![], vec![f]);
    }
}

// -------------------------------------------------------------- python

/// Test-named dependency sets win; `dev` is used only when there is no test set.
fn prefer_test_named(v: Vec<String>) -> Vec<String> {
    let tests: Vec<String> = v.iter().filter(|k| k.as_str() != "dev").cloned().collect();
    if tests.is_empty() { v } else { tests }
}

const PY_SUPPORTED: &[(u32, u32)] = &[(3, 9), (3, 10), (3, 11), (3, 12), (3, 13)];

/// Folder names whose requirements file describes something other than the application.
const PY_NOT_APP_DIRS: &[&str] = &[
    "test",
    "tests",
    "testing",
    "doc",
    "docs",
    "documentation",
    "example",
    "examples",
    "sample",
    "samples",
    "demo",
    "demos",
    "fixture",
    "fixtures",
    "benchmark",
    "benchmarks",
    "scripts",
    "tools",
    "tutorial",
    "tutorials",
    "notebooks",
];

/// A `requirements*.txt` makes a Python module at the root, in `requirements/`, or in a folder up to two levels down
/// that holds Python source and is not tests, docs or examples (a `python-backend/` next to a `ui/`).
fn py_requirements_counts(ctx: &Ctx, p: &Path) -> bool {
    let comps: Vec<String> = p.components().map(|c| c.as_os_str().to_string_lossy().to_ascii_lowercase()).collect();
    match comps.len() {
        1 => return true,
        2 | 3 => {}
        _ => return false,
    }
    let dirs = &comps[..comps.len() - 1];
    if dirs.iter().any(|d| PY_NOT_APP_DIRS.contains(&d.as_str()) || d.starts_with('.')) {
        return false;
    }
    let dir = p.parent().unwrap();
    ctx.files.iter().any(|f| f.starts_with(dir) && f.extension().is_some_and(|e| e == "py"))
}

pub fn python(ctx: &mut Ctx, manifests: &[PathBuf]) -> anyhow::Result<()> {
    let mut dirs: Vec<String> = manifests
        .iter()
        .filter(|p| {
            let n = p.file_name().unwrap().to_string_lossy();
            n == "pyproject.toml"
                || n == "setup.py"
                || n == "setup.cfg"
                || (n.starts_with("requirements") && n.ends_with(".txt") && py_requirements_counts(ctx, p))
        })
        .map(|p| dir_of(p))
        .collect();
    dirs.sort_by_key(|d| (d.matches('/').count(), d.clone()));
    dirs.dedup();
    for dir in dirs {
        if ctx.modules.iter().any(|m| {
            m.ecosystem == Ecosystem::Python
                && (m.path == dir || (m.path != "." && dir.starts_with(&format!("{}/", m.path))))
        }) {
            continue;
        }
        let module = Ctx::module_id(Ecosystem::Python, &dir);
        let p = |f: &str| if dir == "." { f.to_string() } else { format!("{dir}/{f}") };
        let pyproject_text = read(ctx, &p("pyproject.toml"));
        let pyproject: Option<toml::Table> = pyproject_text.as_deref().and_then(|t| t.parse().ok());
        let setup_cfg = read(ctx, &p("setup.cfg")).unwrap_or_default();
        let has_setup_py = ctx.has(&dir, "setup.py");
        let mut manifests_v = vec![];
        for f in ["pyproject.toml", "setup.py", "setup.cfg"] {
            if ctx.has(&dir, f) {
                manifests_v.push(p(f));
            }
        }
        // Requirements files at the module root or in requirements/.
        let mut reqs: Vec<String> = vec![];
        let base = ctx.root.join(&dir);
        for sub in [base.clone(), base.join("requirements")] {
            if let Ok(rd) = std::fs::read_dir(&sub) {
                let mut v: Vec<_> = rd
                    .filter_map(|e| e.ok())
                    .map(|e| e.path())
                    .filter(|x| x.extension().is_some_and(|e| e == "txt" || e == "in"))
                    .collect();
                v.sort();
                for x in v {
                    let n = x.file_name().unwrap().to_string_lossy().to_string();
                    let in_req_dir = x.parent().is_some_and(|pp| pp.ends_with("requirements"));
                    if (n.starts_with("requirements") || in_req_dir || n.contains("test")) && n.ends_with(".txt") {
                        reqs.push(ctx.rel(&x));
                    }
                }
            }
        }
        manifests_v.extend(reqs.iter().cloned());
        // Version.
        let mut tc = toolchain("python", "3.12".into(), "python:3.12-slim-bookworm".into(), Confidence::Assumed, None);
        if let Some(t) = read(ctx, &p(".python-version")).or_else(|| read(ctx, ".python-version")) {
            if let Some((a, b)) = lower_bound(t.trim()) {
                tc = toolchain(
                    "python",
                    format!("{a}.{b}"),
                    format!("python:{a}.{b}-slim-bookworm"),
                    Confidence::Certain,
                    Some(SourceSpan { path: p(".python-version"), line: Some(1) }),
                );
            }
        } else if let Some(spec) = pyproject
            .as_ref()
            .and_then(|t| t.get("project")?.get("requires-python")?.as_str().map(String::from))
            // Poetry's own spelling (`python = "^3.9"` under [tool.poetry.dependencies]): a project locked years
            // ago (asyncpg 0.25 has no wheel for 3.12) runs on the oldest interpreter it declares.
            .or_else(|| {
                pyproject.as_ref().and_then(|t| {
                    t.get("tool")?.get("poetry")?.get("dependencies")?.get("python")?.as_str().map(String::from)
                })
            })
            .or_else(|| {
                setup_cfg
                    .lines()
                    .find(|l| l.trim_start().starts_with("python_requires"))
                    .and_then(|l| l.split_once('='))
                    .map(|(_, v)| v.trim().to_string())
            })
            && let Some((a, b)) = choose(PY_SUPPORTED, &spec)
        {
            let src = if pyproject_text
                .as_deref()
                .is_some_and(|t| t.contains("requires-python") || t.contains("[tool.poetry.dependencies]"))
            {
                p("pyproject.toml")
            } else {
                p("setup.cfg")
            };
            let text = read(ctx, &src).unwrap_or_default();
            tc = toolchain(
                "python",
                format!("{a}.{b}"),
                format!("python:{a}.{b}-slim-bookworm"),
                Confidence::Likely,
                Some(SourceSpan { path: src, line: line_of(&text, "requires").or_else(|| line_of(&text, "python =")) }),
            );
        }
        // Dependency text used to detect the test runner.
        let mut dep_text = pyproject_text.clone().unwrap_or_default();
        dep_text.push_str(&setup_cfg);
        for r in &reqs {
            dep_text.push_str(&read(ctx, r).unwrap_or_default());
        }
        dep_text.push_str(&read(ctx, &p("tox.ini")).unwrap_or_default());
        let has_pytest_cfg = ctx.has(&dir, "pytest.ini")
            || ctx.has(&dir, "conftest.py")
            || pyproject.as_ref().is_some_and(|t| t.get("tool").and_then(|x| x.get("pytest")).is_some())
            || setup_cfg.contains("[tool:pytest]");
        let mentions_pytest = dep_text.contains("pytest");
        let test_files = ctx
            .files
            .iter()
            .filter(|f| {
                let fs = f.to_string_lossy();
                (dir == "." || fs.starts_with(&format!("{dir}/")))
                    && f.extension().is_some_and(|e| e == "py")
                    && f.file_name().is_some_and(|n| {
                        let n = n.to_string_lossy();
                        n.starts_with("test_") || n.ends_with("_test.py")
                    })
            })
            .count();
        let mut facts = vec![];
        if let Some(pt) = &pyproject_text {
            facts.push(Ctx::fact(
                "python_project",
                "pyproject.toml",
                &p("pyproject.toml"),
                line_of(pt, "[project]"),
                Confidence::Certain,
            ));
        }
        facts.push(Ctx::fact(
            "test_files",
            format!("{test_files} test_*.py/*_test.py file(s)"),
            &dir,
            None,
            Confidence::Likely,
        ));
        ctx.modules.push(Module {
            id: module.clone(),
            path: dir.clone(),
            ecosystem: Ecosystem::Python,
            manifests: manifests_v,
            toolchain: tc,
            facts,
        });
        // Install command.
        let mut steps = vec!["python -m pip install -q --upgrade pip".to_string()];
        let mut install_facts = vec![];
        let installable =
            pyproject.as_ref().is_some_and(|t| t.get("project").is_some() || t.get("build-system").is_some())
                || has_setup_py;
        // A Poetry project (dependencies under [tool.poetry], no PEP 621 [project] table) is installed the way its
        // README says: `poetry install`, from poetry.lock when it has one, into the sandbox's own interpreter. Many are
        // applications rather than packages (their own name matches no directory: poetry-core cannot build them), so the
        // project itself is installed afterwards on a best-effort basis only (a `src/` layout needs it, an app does not).
        let poetry_only = pyproject
            .as_ref()
            .is_some_and(|t| t.get("project").is_none() && t.get("tool").and_then(|x| x.get("poetry")).is_some());
        if poetry_only {
            steps.push("python -m pip install -q poetry".into());
            steps.push("poetry config virtualenvs.create false".into());
            steps.push("poetry install --no-interaction --no-root".into());
            steps.push("{ python -m pip install -q -e . || python -m pip install -q . || true; }".into());
            install_facts.push(Ctx::fact(
                "poetry_install",
                if ctx.has(&dir, "poetry.lock") {
                    "poetry install from poetry.lock"
                } else {
                    "poetry install (no lock file)"
                },
                &p("pyproject.toml"),
                None,
                Confidence::Likely,
            ));
        } else if installable {
            let extras: Vec<String> = pyproject
                .as_ref()
                .and_then(|t| {
                    t.get("project")?
                        .get("optional-dependencies")?
                        .as_table()
                        .map(|o| o.keys().cloned().collect::<Vec<_>>())
                })
                .unwrap_or_default()
                .into_iter()
                .filter(|k| ["test", "tests", "testing", "dev"].contains(&k.as_str()))
                .collect();
            let extras = prefer_test_named(extras);
            if extras.is_empty() {
                steps.push(editable_or_plain("."));
            } else {
                steps.push(editable_or_plain(&format!("'.[{}]'", extras.join(","))));
                install_facts.push(Ctx::fact(
                    "test_extras",
                    extras.join(","),
                    &p("pyproject.toml"),
                    None,
                    Confidence::Certain,
                ));
            }
        }
        let groups: Vec<String> = pyproject
            .as_ref()
            .and_then(|t| t.get("dependency-groups")?.as_table().map(|o| o.keys().cloned().collect::<Vec<_>>()))
            .unwrap_or_default()
            .into_iter()
            .filter(|k| ["test", "tests", "testing", "dev"].contains(&k.as_str()))
            .collect();
        let groups = prefer_test_named(groups);
        for g in &groups {
            steps.push(format!("python -m pip install -q --group {g}"));
            install_facts.push(Ctx::fact("dependency_group", g, &p("pyproject.toml"), None, Confidence::Certain));
        }
        for r in &reqs {
            let n = Path::new(r).file_name().unwrap().to_string_lossy().to_string();
            let wanted =
                n == "requirements.txt" || n.contains("test") || n.contains("dev") || r.contains("requirements/");
            if wanted && !n.contains("docs") && !n.contains("typing") && !n.contains("build") {
                let relr = if dir == "." { r.clone() } else { r.trim_start_matches(&format!("{dir}/")).to_string() };
                steps.push(format!("python -m pip install -q -r {relr}"));
                install_facts.push(Ctx::fact("requirements", r, r, None, Confidence::Likely));
            }
        }
        let runner = if has_pytest_cfg || mentions_pytest {
            Some("pytest")
        } else if test_files > 0 {
            Some("unittest")
        } else {
            None
        };
        if runner == Some("pytest") && !mentions_pytest {
            steps.push("python -m pip install -q pytest".into());
            install_facts.push(Ctx::fact(
                "pytest_added",
                "pytest configuration present but not declared as a dependency",
                &dir,
                None,
                Confidence::Assumed,
            ));
        }
        // The sandbox image is a slim one without `git`. A project that drives git (GitPython refuses to import
        // without the executable, so every test module that imports it fails at collection), builds a version from
        // it, or installs from a `git+` URL needs it before anything else runs; the prepare phase has the network.
        let dep_lower = dep_text.to_ascii_lowercase();
        if steps.len() > 1
            && ["gitpython", "dulwich", "pygit2", "setuptools_scm", "setuptools-scm", "versioneer", "git+"]
                .iter()
                .any(|k| dep_lower.contains(k))
        {
            steps.insert(
                0,
                "{ command -v git >/dev/null 2>&1 || { apt-get update -qq && apt-get install -y -qq --no-install-recommends git; } >/dev/null 2>&1 || { apk add --no-cache git; } >/dev/null 2>&1 || true; }".into(),
            );
            install_facts.push(Ctx::fact(
                "git_added",
                "the dependencies use git, which the slim sandbox image lacks",
                &dir,
                None,
                Confidence::Likely,
            ));
        }
        if steps.len() > 1 {
            ctx.target(
                &module,
                TargetKind::Install,
                "pip",
                vec!["sh".into(), "-c".into(), steps.join(" && ")],
                &dir,
                s(&["exit"]),
                s(&["network:prepare"]),
                install_facts,
            );
        }
        match runner {
            Some("pytest") => {
                let out = format!("{OUT}/{}.junit.xml", slug(&module));
                ctx.target(
                    &module,
                    TargetKind::Test,
                    "pytest",
                    vec![
                        "python".into(),
                        "-m".into(),
                        "pytest".into(),
                        "-q".into(),
                        "-p".into(),
                        "no:cacheprovider".into(),
                        format!("--junitxml={out}"),
                    ],
                    &dir,
                    vec![format!("junit:{out}")],
                    vec![],
                    vec![Ctx::fact(
                        "test_runner",
                        "pytest",
                        &dir,
                        None,
                        if has_pytest_cfg { Confidence::Certain } else { Confidence::Likely },
                    )],
                );
            }
            Some(_) => ctx.target(
                &module,
                TargetKind::Test,
                "unittest",
                s(&["python", "-m", "unittest", "discover", "-v"]),
                &dir,
                s(&["unittest:stderr"]),
                vec![],
                vec![Ctx::fact(
                    "test_runner",
                    "unittest (test files, no pytest configuration)",
                    &dir,
                    None,
                    Confidence::Likely,
                )],
            ),
            None => ctx.gap(
                &module,
                Capability::Execute,
                "tests",
                "no test files or test configuration; workload generation (R5) is the path for untested code",
                false,
            ),
        }
        // The README's run line is the launch target (a server started the way its authors say).
        let readme = ["README.md", "readme.md"].iter().find_map(|n| {
            let rel = p(n);
            read(ctx, &rel).map(|t| (rel, t))
        });
        let readme =
            readme.or_else(|| ["README.md", "readme.md"].iter().find_map(|n| read(ctx, n).map(|t| (n.to_string(), t))));
        if let Some((rel, text)) = readme
            && let Some((line, cmd)) = py_run_line(&text)
        {
            ctx.target(
                &module,
                TargetKind::Launch,
                "python",
                cmd.split_whitespace().map(String::from).collect(),
                &dir,
                s(&["exit"]),
                vec![],
                vec![Ctx::fact("run_line", cmd, &rel, Some(line), Confidence::Likely)],
            );
        }
    }
    Ok(())
}

/// The first README line that starts a Python server (`python -m uvicorn main:app --reload --port 8000`), without
/// the reloader, and its 1-based line number.
fn py_run_line(readme: &str) -> Option<(u32, String)> {
    const STARTS: [&str; 7] =
        ["python -m uvicorn ", "uvicorn ", "python -m flask ", "flask run", "fastapi run", "fastapi dev", "gunicorn "];
    readme.lines().enumerate().find_map(|(i, l)| {
        let l = l.trim().trim_start_matches(['$', '>']).trim();
        STARTS.iter().any(|s| l.starts_with(s)).then(|| {
            let cmd = l.split_whitespace().filter(|w| *w != "--reload").collect::<Vec<_>>().join(" ");
            (i as u32 + 1, cmd)
        })
    })
}

// ------------------------------------------------------------------ go

pub fn go(ctx: &mut Ctx, manifests: &[PathBuf]) -> anyhow::Result<()> {
    for p in manifests.iter().filter(|p| p.file_name().is_some_and(|n| n == "go.mod")) {
        let dir = dir_of(p);
        let rel = p.to_string_lossy().replace('\\', "/");
        let text = read(ctx, &rel).unwrap_or_default();
        let module = Ctx::module_id(Ecosystem::Go, &dir);
        let ver = text.lines().find_map(|l| l.trim().strip_prefix("go ").map(|v| v.trim().to_string()));
        let tc = match ver.as_deref().and_then(lower_bound) {
            Some((a, b)) => toolchain(
                "go",
                format!("{a}.{b}"),
                format!("golang:{a}.{b}-bookworm"),
                Confidence::Certain,
                Some(SourceSpan { path: rel.clone(), line: line_of(&text, "go ") }),
            ),
            None => toolchain("go", "1.23".into(), "golang:1.23-bookworm".into(), Confidence::Assumed, None),
        };
        let name = text
            .lines()
            .find_map(|l| l.trim().strip_prefix("module ").map(|v| v.trim().to_string()))
            .unwrap_or_default();
        let prefix = if dir == "." { String::new() } else { format!("{dir}/") };
        let tests = ctx
            .files
            .iter()
            .filter(|f| f.to_string_lossy().starts_with(&prefix) && f.to_string_lossy().ends_with("_test.go"))
            .count();
        ctx.modules.push(Module {
            id: module.clone(),
            path: dir.clone(),
            ecosystem: Ecosystem::Go,
            manifests: vec![rel.clone()],
            toolchain: tc,
            facts: vec![Ctx::fact("go_module", name, &rel, line_of(&text, "module "), Confidence::Certain)],
        });
        if text.contains("require") {
            ctx.target(
                &module,
                TargetKind::Install,
                "go",
                s(&["go", "mod", "download"]),
                &dir,
                s(&["exit"]),
                s(&["network:prepare"]),
                vec![],
            );
        }
        ctx.target(&module, TargetKind::Build, "go", s(&["go", "build", "./..."]), &dir, s(&["exit"]), vec![], vec![]);
        if tests > 0 {
            ctx.target(
                &module,
                TargetKind::Test,
                "go",
                s(&["go", "test", "-json", "./..."]),
                &dir,
                s(&["go-json:stdout"]),
                vec![],
                vec![Ctx::fact("test_files", format!("{tests} *_test.go file(s)"), &dir, None, Confidence::Certain)],
            );
        } else {
            ctx.gap(&module, Capability::Execute, "tests", "no *_test.go files", false);
        }
    }
    Ok(())
}

// ----------------------------------------------------------------- jvm

const JAVA_SUPPORTED: &[(u32, u32)] = &[(8, 0), (11, 0), (17, 0), (21, 0), (25, 0)];

fn java_version(text: &str) -> Option<(u32, String)> {
    let pats = [
        ("JavaLanguageVersion.of(", ")"),
        ("jvmToolchain(", ")"),
        ("<maven.compiler.release>", "<"),
        ("<maven.compiler.source>", "<"),
        ("<java.version>", "<"),
        ("<release>", "<"),
        ("JavaVersion.VERSION_", "\n"),
        ("sourceCompatibility", "\n"),
    ];
    for (start, end) in pats {
        if let Some(i) = text.find(start) {
            let rest = &text[i + start.len()..];
            let raw = rest.split(end).next().unwrap_or("");
            let digits: String = raw.chars().filter(|c| c.is_ascii_digit() || *c == '.' || *c == '_').collect();
            let digits = digits.replace('_', ".");
            let v = digits.trim_start_matches("1.");
            if let Some(n) = v.split('.').next().and_then(|m| m.parse::<u32>().ok()) {
                return Some((n, start.to_string()));
            }
        }
    }
    None
}

fn java_image(v: u32) -> u32 {
    JAVA_SUPPORTED.iter().map(|x| x.0).find(|x| *x >= v).unwrap_or(25)
}

pub fn jvm(ctx: &mut Ctx, manifests: &[PathBuf]) -> anyhow::Result<()> {
    let mut cands: Vec<(String, &str)> = vec![];
    for p in manifests {
        let n = p.file_name().unwrap().to_string_lossy().to_string();
        let kind = match n.as_str() {
            "settings.gradle" | "settings.gradle.kts" | "build.gradle" | "build.gradle.kts" => "gradle",
            "pom.xml" => "maven",
            _ => continue,
        };
        cands.push((dir_of(p), kind));
    }
    cands.sort_by_key(|(d, k)| (d.matches('/').count(), d.clone(), *k));
    cands.dedup();
    let mut seen_dirs: Vec<String> = vec![];
    for (dir, _) in cands.clone() {
        if seen_dirs.contains(&dir)
            || claimed(ctx, &dir)
            || ctx
                .modules
                .iter()
                .any(|m| m.ecosystem == Ecosystem::Jvm && (m.path == "." || dir.starts_with(&format!("{}/", m.path))))
        {
            continue;
        }
        seen_dirs.push(dir.clone());
        let module = Ctx::module_id(Ecosystem::Jvm, &dir);
        let kinds: Vec<&str> = cands.iter().filter(|(d, _)| *d == dir).map(|(_, k)| *k).collect();
        let tool = if kinds.len() > 1 {
            match ctx.decision(&module, "build tool").cloned() {
                Some(d) => d,
                None => {
                    ctx.ambiguity(
                        &module,
                        "build tool",
                        s(&["gradle", "maven"]),
                        format!("both Gradle and Maven build files in {dir}"),
                    );
                    ctx.modules.push(Module {
                        id: module.clone(),
                        path: dir.clone(),
                        ecosystem: Ecosystem::Jvm,
                        manifests: vec![],
                        toolchain: toolchain(
                            "java",
                            "21".into(),
                            "eclipse-temurin:21-jdk".into(),
                            Confidence::Assumed,
                            None,
                        ),
                        facts: vec![],
                    });
                    ctx.gap(
                        &module,
                        Capability::Execute,
                        "build/test",
                        "blocked until the build-tool ambiguity is decided",
                        true,
                    );
                    continue;
                }
            }
        } else {
            kinds[0].to_string()
        };
        let p = |f: &str| if dir == "." { f.to_string() } else { format!("{dir}/{f}") };
        let build_files: Vec<String> = if tool == "gradle" {
            ["settings.gradle", "settings.gradle.kts", "build.gradle", "build.gradle.kts"]
                .iter()
                .filter(|f| ctx.has(&dir, f))
                .map(|f| p(f))
                .collect()
        } else {
            vec![p("pom.xml")]
        };
        let all_text: String = build_files.iter().filter_map(|f| read(ctx, f)).collect::<Vec<_>>().join("\n");
        // Subprojects/modules are part of this module (multi-module build).
        let mut subs = vec![];
        if tool == "gradle" {
            for l in all_text.lines().filter(|l| l.trim_start().starts_with("include")) {
                for part in l.split(['\'', '"']).skip(1).step_by(2) {
                    subs.push(part.trim_start_matches(':').replace(':', "/"));
                }
            }
        } else {
            let mut rest = all_text.as_str();
            while let Some(i) = rest.find("<module>") {
                let r = &rest[i + 8..];
                if let Some(j) = r.find("</module>") {
                    subs.push(r[..j].trim().to_string());
                }
                rest = r;
            }
        }
        for sdir in &subs {
            ctx.claimed.push(PathBuf::from(if dir == "." { sdir.clone() } else { format!("{dir}/{sdir}") }));
        }
        let (jv, jsrc) = match java_version(&all_text) {
            Some((v, how)) => (v, Some(how)),
            None => (21, None),
        };
        let img_v = java_image(jv);
        let wrapper = if tool == "gradle" { ctx.has(&dir, "gradlew") } else { ctx.has(&dir, "mvnw") };
        let image = match (tool.as_str(), wrapper) {
            (_, true) => format!("eclipse-temurin:{img_v}-jdk"),
            ("gradle", false) => format!("gradle:8-jdk{img_v}"),
            _ => format!("maven:3.9-eclipse-temurin-{img_v}"),
        };
        let tc = toolchain(
            "java",
            jv.to_string(),
            image,
            if jsrc.is_some() { Confidence::Likely } else { Confidence::Assumed },
            jsrc.as_ref().map(|h| SourceSpan { path: build_files[0].clone(), line: line_of(&all_text, h) }),
        );
        let mut facts = vec![Ctx::fact(
            "build_tool",
            format!("{tool}{}", if wrapper { " (wrapper)" } else { "" }),
            &build_files[0],
            None,
            Confidence::Certain,
        )];
        if !subs.is_empty() {
            facts.push(Ctx::fact("subprojects", subs.join(", "), &build_files[0], None, Confidence::Certain));
        }
        let test_sources = ctx
            .files
            .iter()
            .filter(|f| {
                let fs = f.to_string_lossy();
                (dir == "." || fs.starts_with(&format!("{dir}/"))) && fs.contains("src/test/")
            })
            .count();
        ctx.modules.push(Module {
            id: module.clone(),
            path: dir.clone(),
            ecosystem: Ecosystem::Jvm,
            manifests: build_files.clone(),
            toolchain: tc,
            facts,
        });
        let (exe, tool_name) = match (tool.as_str(), wrapper) {
            ("gradle", true) => ("./gradlew", "gradle-wrapper"),
            ("gradle", false) => ("gradle", "gradle"),
            (_, true) => ("./mvnw", "maven-wrapper"),
            _ => ("mvn", "maven"),
        };
        let (install, test, reports) = if tool == "gradle" {
            (
                s(&[
                    "sh",
                    "-c",
                    &format!(
                        "{exe} --no-daemon --console=plain -I /geo/support/resolve-all.gradle geoResolveAll testClasses"
                    ),
                ]),
                s(&["sh", "-c", &format!("{exe} --no-daemon --console=plain --offline test")]),
                s(&["junit-glob:**/build/test-results/test/*.xml"]),
            )
        } else {
            (
                // Surefire resolves its test-framework provider only when it
                // starts; a method filter matching nothing loads the provider but runs no test.
                s(&[
                    "sh",
                    "-c",
                    &format!(
                        "{exe} -B -q dependency:go-offline test -Dtest=*#geoResolveOnlyNoSuchMethod -Dsurefire.failIfNoSpecifiedTests=false"
                    ),
                ]),
                s(&["sh", "-c", &format!("{exe} -B -o test")]),
                s(&["junit-glob:**/target/surefire-reports/TEST-*.xml"]),
            )
        };
        ctx.target(
            &module,
            TargetKind::Install,
            tool_name,
            install,
            &dir,
            s(&["exit"]),
            s(&["network:prepare"]),
            vec![],
        );
        if test_sources > 0 {
            ctx.target(
                &module,
                TargetKind::Test,
                tool_name,
                test,
                &dir,
                reports,
                vec![],
                vec![Ctx::fact(
                    "test_sources",
                    format!("{test_sources} file(s) under src/test"),
                    &dir,
                    None,
                    Confidence::Likely,
                )],
            );
        } else {
            ctx.gap(&module, Capability::Execute, "tests", "no sources under src/test", false);
        }
    }
    Ok(())
}

// ---------------------------------------------------------------- rust

pub fn rust(ctx: &mut Ctx, manifests: &[PathBuf]) -> anyhow::Result<()> {
    let mut v: Vec<&PathBuf> = manifests.iter().filter(|p| p.file_name().is_some_and(|n| n == "Cargo.toml")).collect();
    v.sort_by_key(|p| p.components().count());
    for p in v {
        let dir = dir_of(p);
        if ctx.modules.iter().any(|m| {
            m.ecosystem == Ecosystem::Rust
                && (m.path == "." || dir.starts_with(&format!("{}/", m.path)) || m.path == dir)
        }) {
            continue;
        }
        let rel = p.to_string_lossy().replace('\\', "/");
        let module = Ctx::module_id(Ecosystem::Rust, &dir);
        let chan =
            read(ctx, &if dir == "." { "rust-toolchain.toml".into() } else { format!("{dir}/rust-toolchain.toml") })
                .and_then(|t| {
                    t.lines().find_map(|l| {
                        l.trim()
                            .strip_prefix("channel")
                            .map(|r| r.trim_start_matches([' ', '=']).trim_matches('"').to_string())
                    })
                });
        let tc = match chan.as_deref().and_then(lower_bound) {
            Some((a, b)) => {
                toolchain("rust", format!("{a}.{b}"), format!("rust:{a}.{b}-slim-bookworm"), Confidence::Certain, None)
            }
            None => toolchain("rust", "1".into(), "rust:1-slim-bookworm".into(), Confidence::Assumed, None),
        };
        ctx.modules.push(Module {
            id: module.clone(),
            path: dir.clone(),
            ecosystem: Ecosystem::Rust,
            manifests: vec![rel],
            toolchain: tc,
            facts: vec![],
        });
        ctx.target(
            &module,
            TargetKind::Install,
            "cargo",
            s(&["cargo", "fetch"]),
            &dir,
            s(&["exit"]),
            s(&["network:prepare"]),
            vec![],
        );
        ctx.target(
            &module,
            TargetKind::Test,
            "cargo",
            s(&["cargo", "test", "--offline"]),
            &dir,
            s(&["libtest:stdout"]),
            vec![],
            vec![],
        );
    }
    Ok(())
}

// -------------------------------------------------------------- dotnet

pub fn dotnet(ctx: &mut Ctx, manifests: &[PathBuf]) -> anyhow::Result<()> {
    let projs: Vec<&PathBuf> = manifests.iter().filter(|p| p.extension().is_some_and(|e| e == "csproj")).collect();
    if projs.is_empty() {
        return Ok(());
    }
    // One module per directory containing a .csproj (solution files only group them).
    for p in projs {
        let dir = dir_of(p);
        if claimed(ctx, &dir) {
            continue;
        }
        let rel = p.to_string_lossy().replace('\\', "/");
        let text = read(ctx, &rel).unwrap_or_default();
        let module = Ctx::module_id(Ecosystem::Dotnet, &dir);
        let tfm = text.split("<TargetFramework>").nth(1).and_then(|r| r.split('<').next()).unwrap_or("").to_string();
        let tc = match tfm.strip_prefix("net").and_then(lower_bound) {
            Some((a, b)) if a >= 5 => toolchain(
                "dotnet",
                format!("{a}.{b}"),
                format!("mcr.microsoft.com/dotnet/sdk:{a}.{b}"),
                Confidence::Certain,
                Some(SourceSpan { path: rel.clone(), line: line_of(&text, "TargetFramework") }),
            ),
            _ => {
                toolchain("dotnet", "8.0".into(), "mcr.microsoft.com/dotnet/sdk:8.0".into(), Confidence::Assumed, None)
            }
        };
        let is_test = ["Microsoft.NET.Test.Sdk", "xunit", "nunit", "MSTest"].iter().any(|k| text.contains(k));
        ctx.modules.push(Module {
            id: module.clone(),
            path: dir.clone(),
            ecosystem: Ecosystem::Dotnet,
            manifests: vec![rel],
            toolchain: tc,
            facts: vec![],
        });
        ctx.target(
            &module,
            TargetKind::Install,
            "dotnet",
            s(&["dotnet", "restore"]),
            &dir,
            s(&["exit"]),
            s(&["network:prepare"]),
            vec![],
        );
        if is_test {
            let out = format!("{OUT}/{}.trx", slug(&module));
            ctx.target(
                &module,
                TargetKind::Test,
                "dotnet",
                vec![
                    "dotnet".into(),
                    "test".into(),
                    "--no-restore".into(),
                    "--logger".into(),
                    format!("trx;LogFileName={out}"),
                ],
                &dir,
                vec![format!("trx:{out}")],
                vec![],
                vec![],
            );
        } else {
            ctx.target(
                &module,
                TargetKind::Build,
                "dotnet",
                s(&["dotnet", "build", "--no-restore"]),
                &dir,
                s(&["exit"]),
                vec![],
                vec![],
            );
        }
    }
    Ok(())
}

// -------------------------------------------------------------- native

pub fn native(ctx: &mut Ctx, manifests: &[PathBuf]) -> anyhow::Result<()> {
    let mut v: Vec<&PathBuf> =
        manifests.iter().filter(|p| p.file_name().is_some_and(|n| n == "CMakeLists.txt")).collect();
    v.sort_by_key(|p| p.components().count());
    for p in v {
        let dir = dir_of(p);
        if ctx
            .modules
            .iter()
            .any(|m| m.ecosystem == Ecosystem::CCpp && (m.path == "." || dir.starts_with(&format!("{}/", m.path))))
        {
            continue;
        }
        let rel = p.to_string_lossy().replace('\\', "/");
        let text = read(ctx, &rel).unwrap_or_default();
        let module = Ctx::module_id(Ecosystem::CCpp, &dir);
        let tc = toolchain("gcc", "12".into(), "debian:bookworm-slim".into(), Confidence::Assumed, None);
        ctx.modules.push(Module {
            id: module.clone(),
            path: dir.clone(),
            ecosystem: Ecosystem::CCpp,
            manifests: vec![rel.clone()],
            toolchain: tc,
            facts: vec![Ctx::fact("build_system", "cmake", &rel, line_of(&text, "project("), Confidence::Certain)],
        });
        ctx.target(
            &module,
            TargetKind::Install,
            "apt",
            s(&["sh", "-c", "command -v cmake >/dev/null || (apt-get update -qq && apt-get install -y -qq --no-install-recommends build-essential cmake >/dev/null)"]),
            &dir,
            s(&["exit"]),
            s(&["network:prepare"]),
            vec![Ctx::fact("tool_install", "compiler and cmake installed from Debian packages during the network phase", &rel, None, Confidence::Assumed)],
        );
        let out = format!("{OUT}/{}.ctest.xml", slug(&module));
        let lower = text.to_lowercase();
        if lower.contains("enable_testing") || lower.contains("add_test") || lower.contains("include(ctest)") {
            ctx.target(
                &module,
                TargetKind::Test,
                "cmake",
                s(&["sh", "-c", &format!("cmake -S . -B /geo/build -DCMAKE_BUILD_TYPE=Debug >/dev/null && cmake --build /geo/build -j4 >/dev/null && ctest --test-dir /geo/build --output-on-failure --output-junit {out}")]),
                &dir,
                vec![format!("junit:{out}")],
                vec![],
                vec![Ctx::fact("ctest", "enable_testing/add_test declared", &rel, line_of(&lower, "enable_testing").or(line_of(&lower, "add_test")), Confidence::Certain)],
            );
        } else {
            ctx.target(
                &module,
                TargetKind::Build,
                "cmake",
                s(&["sh", "-c", "cmake -S . -B /geo/build && cmake --build /geo/build -j4"]),
                &dir,
                s(&["exit"]),
                vec![],
                vec![],
            );
            ctx.gap(
                &module,
                Capability::Execute,
                "tests",
                "CMake project declares no tests (enable_testing/add_test)",
                false,
            );
        }
    }
    // Makefiles not already covered by another module in the same directory.
    for p in manifests.iter().filter(|p| p.file_name().is_some_and(|n| n == "Makefile" || n == "GNUmakefile")) {
        let dir = dir_of(p);
        if ctx.modules.iter().any(|m| m.path == dir) || claimed(ctx, &dir) || dir.matches('/').count() > 1 {
            continue;
        }
        let rel = p.to_string_lossy().replace('\\', "/");
        let text = read(ctx, &rel).unwrap_or_default();
        let target = ["test", "check"].into_iter().find(|t| text.lines().any(|l| l.starts_with(&format!("{t}:"))));
        let module = Ctx::module_id(Ecosystem::Generic, &dir);
        ctx.modules.push(Module {
            id: module.clone(),
            path: dir.clone(),
            ecosystem: Ecosystem::Generic,
            manifests: vec![rel.clone()],
            toolchain: toolchain("make", "4".into(), "debian:bookworm-slim".into(), Confidence::Assumed, None),
            facts: vec![Ctx::fact("build_system", "make", &rel, None, Confidence::Certain)],
        });
        if let Some(t) = target {
            ctx.target(
                &module,
                TargetKind::Install,
                "apt",
                s(&["sh", "-c", "command -v make >/dev/null || (apt-get update -qq && apt-get install -y -qq --no-install-recommends make build-essential >/dev/null)"]),
                &dir,
                s(&["exit"]),
                s(&["network:prepare"]),
                vec![Ctx::fact("tool_install", "make and a C toolchain installed from Debian packages during the network phase", &rel, None, Confidence::Assumed)],
            );
            ctx.target(
                &module,
                TargetKind::Test,
                "make",
                s(&["make", t]),
                &dir,
                s(&["exit"]),
                vec![],
                vec![Ctx::fact("make_target", t, &rel, line_of(&text, &format!("{t}:")), Confidence::Certain)],
            );
        } else {
            ctx.gap(&module, Capability::Execute, "tests", "Makefile has no test/check target", false);
        }
    }
    for p in manifests.iter().filter(|p| p.file_name().is_some_and(|n| n == "meson.build")) {
        let dir = dir_of(p);
        let module = Ctx::module_id(Ecosystem::CCpp, &dir);
        if !ctx.modules.iter().any(|m| m.path == dir) {
            ctx.gap(
                &module,
                Capability::Discover,
                "meson project",
                "Meson discovery is not implemented (R11 cohort); declare targets in geometer.toml",
                true,
            );
        }
    }
    Ok(())
}

pub fn other_dynamic(ctx: &mut Ctx, manifests: &[PathBuf]) -> anyhow::Result<()> {
    for (file, eco, label) in [("Gemfile", Ecosystem::Ruby, "Ruby"), ("composer.json", Ecosystem::Php, "PHP")] {
        for p in manifests.iter().filter(|p| p.file_name().is_some_and(|n| n == file)) {
            let dir = dir_of(p);
            if ctx.modules.iter().any(|m| m.path == dir && m.ecosystem == Ecosystem::Generic) {
                continue;
            }
            let module = Ctx::module_id(eco, &dir);
            ctx.gap(&module, Capability::Discover, &format!("{label} project"), format!("{label} test discovery is an R11 cohort; the generic path works via geometer.toml [[target]] entries"), true);
        }
    }
    let _ = ANALYZER;
    Ok(())
}
