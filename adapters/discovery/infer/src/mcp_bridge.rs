//! The stdio MCP bridge and package installs in a generated image (real-agents slices 8 and 9, deferred D28).
//!
//! A stdio MCP server runs as a child of the agent, so no network call shows Geometer its tools. In a generated
//! framework image the project's MCP configuration is overlaid (the project's files are not changed): the server's
//! command becomes Geometer's bridge ([`PYTHON_BRIDGE`], [`NODE_BRIDGE`]) followed by `--` and the project's own
//! command. The bridge relays JSON-RPC unchanged, registers `tools/list` answers with the tool world, offers each
//! `tools/call` to it before the server sees it (so it is observed, held and faulted like an HTTP MCP call) and
//! reports the outcome (see `adapters/boundaries/inprocess`).
//!
//! An `npx` or `uvx` server (verdict `install`) is installed once at the image's build step, the only moment the
//! network is used; the resolved version and an integrity hash are written to `/geo/mcp-installed.json` and the
//! image is then set offline, so the server starts from what was installed.

use crate::Project;
use crate::mcp_servers::{McpServer, install_runtime};
use serde_json::{Value as J, json};
use std::collections::BTreeSet;

pub const PYTHON_BRIDGE: &str = include_str!("../../../boundaries/inprocess/python/geo_mcp_bridge.py");
pub const NODE_BRIDGE: &str = include_str!("../../../boundaries/inprocess/node/geo-mcp-bridge.mjs");

/// Records what a build step installed: manager, name, resolved version, integrity (npm: the lockfile's `sha512`;
/// PyPI: the sha256 of the installed distribution's `RECORD`, which lists every installed file with its own hash).
const RECORD_NODE: &str = r#"import { execSync } from 'node:child_process';
import { createHash } from 'node:crypto';
import fs from 'node:fs';
const given = process.argv[2];
const root = execSync('npm root -g').toString().trim();
let lock = {};
try { lock = JSON.parse(fs.readFileSync(`${root}/.package-lock.json`, 'utf8')).packages || {}; } catch (e) { /* no hidden lockfile */ }
// A registry package is named; a git or URL spec has no name until it is installed: the newest global package is it.
const isSpec = /[:#]/.test(given) || /^[^@][^/]*\/[^/]+$/.test(given);
let name = given;
if (isSpec) {
  const tops = [];
  for (const d of fs.readdirSync(root)) {
    if (d.startsWith('.') || d === 'npm' || d === 'corepack') continue;
    for (const n of d.startsWith('@') ? fs.readdirSync(`${root}/${d}`).map((x) => `${d}/${x}`) : [d]) tops.push([n, fs.statSync(`${root}/${n}`).mtimeMs]);
  }
  tops.sort((x, y) => y[1] - x[1]);
  if (!tops.length) { console.error(`geometer: the installed package of ${given} was not found`); process.exit(1); }
  name = tops[0][0];
}
const ent = lock[`node_modules/${name}`] || {};
const pj = JSON.parse(fs.readFileSync(`${root}/${name}/package.json`, 'utf8'));
let bin = null;
if (typeof pj.bin === 'string') bin = pj.bin; else if (pj.bin) bin = pj.bin[name.split('/').pop()] || Object.values(pj.bin)[0];
let integrity = ent.integrity || null, commit = ent.resolved && ent.resolved.includes('#') ? ent.resolved.split('#').pop() : null;
if (isSpec && given.startsWith('https://')) {
  // The hash of the tarball the address served at install time.
  integrity = 'sha512-' + createHash('sha512').update(Buffer.from(await (await fetch(given)).arrayBuffer())).digest('base64');
} else if (isSpec) {
  const [addr, ref] = given.split('#');
  const url = addr.startsWith('github:') ? `https://github.com/${addr.slice(7)}.git` : addr.replace(/^git\+/, '');
  if (ref && /^[0-9a-f]{7,40}$/.test(ref)) commit = ref;
  else try { commit = execSync(`git ls-remote ${JSON.stringify(url)} ${JSON.stringify(ref || 'HEAD')}`).toString().split(/\s/)[0] || null; } catch (e) { /* not resolvable */ }
}
fs.appendFileSync('/geo/mcp-installed.json', JSON.stringify({ manager: 'npm', name, spec: isSpec ? given : null, version: pj.version, integrity, resolved: isSpec ? given : (ent.resolved || null), commit, bin: bin ? `${root}/${name}/${bin}` : null }) + '\n');
"#;
const RECORD_PY: &str = r#"import glob, hashlib, json, re, subprocess, sys
given = sys.argv[1]
base = subprocess.check_output(['uv', 'tool', 'dir']).decode().strip()
is_spec = ':' in given or given.startswith('git+')
key = re.sub(r'^(git\+)?https?://[^/]+/', '', given.split('#')[0]).replace('.git', '')
found = []
for rec in glob.glob('%s/*/lib/python*/site-packages/*.dist-info/RECORD' % base):
    d = rec.rsplit('/', 1)[0]
    if is_spec:
        try:
            du = json.load(open(d + '/direct_url.json'))
        except (OSError, ValueError):
            continue
        if key in du.get('url', ''):
            found.append((rec, du))
    elif re.sub(r'[-_.]+', '_', d.split('/')[-1].rsplit('-', 1)[0]).lower() == re.sub(r'[-_.]+', '_', given).lower():
        found.append((rec, {}))
if not found:
    sys.exit('geometer: the installed distribution of %s was not found' % given)
rec, du = found[0]
dist = rec.split('/')[-2][: -len('.dist-info')]
name, version = dist.rsplit('-', 1)
digest = hashlib.sha256(open(rec, 'rb').read()).hexdigest()
commit = (du.get('vcs_info') or {}).get('commit_id')
arch = (du.get('archive_info') or {}).get('hash')
open('/geo/mcp-installed.json', 'a').write(json.dumps({'manager': 'pypi', 'name': name, 'spec': given if is_spec else None, 'version': version, 'integrity': 'sha256:' + digest, 'resolved': du.get('url'), 'commit': commit, 'archive_hash': arch}) + '\n')
"#;

/// What the generated Dockerfile gets, and what could not be bridged.
#[derive(Debug, Default, PartialEq)]
pub struct Additions {
    /// Text appended to the generated Dockerfile (empty when nothing is bridged).
    pub dockerfile: String,
    /// Servers now behind the bridge.
    pub bridged: Vec<String>,
    /// Servers that run or install but are declared where the overlay cannot reach (source, an image heredoc).
    pub unbridged: Vec<(String, String)>,
}

fn same(a: &McpServer, command: &str, args: &[String]) -> bool {
    a.command.as_deref() == Some(command) && a.args == args
}

/// The configuration text with each matching stdio server's command replaced by the bridge. `None` when nothing
/// in it matches.
pub fn rewrite_config(text: &str, servers: &[McpServer], runtime: &str) -> Option<String> {
    let mut v: J = serde_json::from_str(text).ok()?;
    let (cmd, script) =
        if runtime == "node" { ("node", "/geo/geo-mcp-bridge.mjs") } else { ("python3", "/geo/geo_mcp_bridge.py") };
    let mut changed = false;
    fn walk(v: &mut J, servers: &[McpServer], cmd: &str, script: &str, changed: &mut bool, depth: usize) {
        if depth > 6 {
            return;
        }
        match v {
            J::Object(m) => {
                if let Some(c) = m.get("command").and_then(|c| c.as_str()).map(String::from) {
                    let args: Vec<String> = m
                        .get("args")
                        .and_then(|a| a.as_array())
                        .map(|a| a.iter().filter_map(|x| x.as_str().map(String::from)).collect())
                        .unwrap_or_default();
                    if let Some(s) =
                        servers.iter().find(|s| matches!(s.verdict.as_str(), "run" | "install") && same(s, &c, &args))
                    {
                        // A credential the host would pass is replaced by a placeholder when a simulated provider answers.
                        let (penv, args) = s.with_placeholders();
                        if !s.placeholders.is_empty()
                            && let Some(e) = m.get_mut("env").and_then(|e| e.as_object_mut())
                        {
                            for k in &s.placeholders {
                                if e.contains_key(k) {
                                    e.insert(k.clone(), json!(penv[k]));
                                }
                            }
                        }
                        let mut na: Vec<String> = vec![script.into(), "--name".into(), s.name.clone()];
                        if let Some(p) = &s.package {
                            na.extend(["--package".into(), p.source.clone().unwrap_or_else(|| p.name.clone())]);
                        }
                        na.push("--".into());
                        na.push(c);
                        na.extend(args);
                        m.insert("command".into(), json!(cmd));
                        m.insert("args".into(), json!(na));
                        *changed = true;
                        return;
                    }
                }
                for x in m.values_mut() {
                    walk(x, servers, cmd, script, changed, depth + 1);
                }
            }
            J::Array(a) => a.iter_mut().for_each(|x| walk(x, servers, cmd, script, changed, depth + 1)),
            _ => {}
        }
    }
    walk(&mut v, servers, cmd, script, &mut changed, 0);
    changed.then(|| serde_json::to_string_pretty(&v).unwrap_or_default() + "\n")
}

fn sh_quote(s: &str) -> String {
    format!("'{}'", s.replace('\'', "'\\''"))
}

/// The bridge script and the tool world's address, as Dockerfile lines (shared by the generated image and the derived one).
fn bridge_lines(runtime: &str) -> String {
    let (bridge_path, bridge_text) = if runtime == "node" {
        ("/geo/geo-mcp-bridge.mjs", NODE_BRIDGE)
    } else {
        ("/geo/geo_mcp_bridge.py", PYTHON_BRIDGE)
    };
    let mut df = format!("COPY <<\"EOF\" {bridge_path}\n{bridge_text}EOF\n");
    // MCP hosts start a stdio server with a scrubbed environment, so the bridge also reads the tool world's address
    // from a file. This image exists only inside Geometer's sandbox.
    df.push_str(&format!(
        "COPY <<\"EOF\" /geo/mcp-bridge.json\n{{\"url\": \"http://{}\"}}\nEOF\n",
        crate::inprocess::HOST
    ));
    df
}

/// The lines to append to a generated framework Dockerfile for the project's runnable and installable MCP servers.
pub fn additions(project: &Project, servers: &[McpServer], dir: &str) -> Additions {
    let mut out = Additions::default();
    let Some(runtime) = install_runtime(project) else { return out };
    let todo: Vec<&McpServer> = servers
        .iter()
        .filter(|s| matches!(s.verdict.as_str(), "run" | "install"))
        .filter(|s| s.package.as_ref().is_none_or(|p| (p.manager == "npm") == (runtime == "node")))
        .collect();
    if todo.is_empty() {
        return out;
    }
    let mut df = String::from(
        "# Geometer's stdio MCP bridge (slices 8 and 9): the servers below run behind it; the project's files are not changed.\n",
    );
    df.push_str(&bridge_lines(runtime));
    // Packages: installed now, with the network; recorded; then offline.
    let packages: Vec<&crate::mcp_servers::Package> = todo.iter().filter_map(|s| s.package.as_ref()).collect();
    if !packages.is_empty() {
        let (rec_path, rec_text) = if runtime == "node" {
            ("/geo/record-mcp-package.mjs", RECORD_NODE)
        } else {
            ("/geo/record_mcp_package.py", RECORD_PY)
        };
        df.push_str(&format!("COPY <<\"EOF\" {rec_path}\n{rec_text}EOF\n"));
        let mut seen = BTreeSet::new();
        if runtime == "python" {
            df.push_str("RUN pip install --no-cache-dir uv\n");
        }
        for p in packages {
            if !seen.insert(p.install_spec()) {
                continue;
            }
            let spec = sh_quote(&p.install_spec());
            // The recorder is given the package's name, or the source spec it has to find by address.
            let rec_arg = sh_quote(p.source.as_deref().unwrap_or(&p.name));
            if p.source.as_deref().is_some_and(|x| !x.starts_with("https://")) {
                df.push_str("RUN (command -v git >/dev/null || (apt-get update && apt-get install -y --no-install-recommends git && rm -rf /var/lib/apt/lists/*))\n");
            }
            df.push_str(&if runtime == "node" {
                format!("RUN npm install -g {spec} && node {rec_path} {rec_arg}\n")
            } else {
                format!("RUN uv tool install {spec} && python {rec_path} {rec_arg}\n")
            });
        }
        df.push_str(if runtime == "node" { "ENV npm_config_offline=true\n" } else { "ENV UV_OFFLINE=1\n" });
    }
    // The configuration files the project declares, each overlaid once.
    let mut files = BTreeSet::new();
    for s in &todo {
        let at = s.at.as_str();
        let path = project.root.join(at);
        let in_image =
            if dir.is_empty() { Some(at.to_string()) } else { at.strip_prefix(&format!("{dir}/")).map(String::from) };
        if at.ends_with(".json")
            && path.is_file()
            && let Some(img) = in_image
        {
            files.insert((at.to_string(), img));
        } else {
            out.unbridged.push((
                s.name.clone(),
                format!("declared in {at}, which is not a configuration file the generated image can overlay"),
            ));
        }
    }
    for (at, img) in files {
        let Some(text) = crate::util::read(&project.root.join(&at)) else { continue };
        let text = geo_discover::mcp_wrap::unwrapped_text(&text); // a wrapped entry is bridged as the original (ADR-0053)
        if let Some(new) = rewrite_config(&text, servers, runtime) {
            df.push_str(&format!("COPY <<\"EOF\" /app/{img}\n{new}EOF\n"));
            for s in todo.iter().filter(|s| s.at == at) {
                out.bridged.push(s.name.clone());
            }
        }
    }
    if !out.bridged.is_empty() {
        out.dockerfile = df;
    }
    out
}

/// The bridge layer for one service whose image the person wrote (D28): what is added to it, and which servers it covers.
#[derive(Debug, Default, PartialEq)]
pub struct Derivation {
    pub service: String,
    /// `mcp-derive/<service>.json` in the declarations: the lines added after `FROM`, per bridge runtime.
    pub file: String,
    pub json: String,
    /// Servers behind the bridge when the image has python3 or node.
    pub bridged: Vec<String>,
}

/// The sh function that puts each rewritten configuration over the image's own copy of the same file (found by name
/// and by identical content, so the project's WORKDIR and COPY lines do not have to be reconstructed).
const PLACE_SCRIPT: &str = r#"#!/bin/sh
: > /geo/mcp-derived.txt
place() {
  n="$1"; base="$2"; found=0
  for f in $(find / -xdev -name "$base" -type f ! -path '/geo/*' ! -path '/proc/*' 2>/dev/null); do
    if [ "$(cat "$f")" = "$(cat "/geo/mcp-config-$n.orig")" ]; then
      cat "/geo/mcp-config-$n.new" > "$f" && echo "placed $f" >> /geo/mcp-derived.txt && found=1
    fi
  done
  [ "$found" = 1 ] || echo "missing $base" >> /geo/mcp-derived.txt
}
"#;

fn derived_body(runtime: &str, configs: &[(String, String, String)]) -> String {
    let mut b =
        String::from("# Geometer's stdio MCP bridge over this image (D28): the project's files are not changed.\n");
    b.push_str(&bridge_lines(runtime));
    let mut script = String::from(PLACE_SCRIPT);
    for (i, (base, orig, new)) in configs.iter().enumerate() {
        b.push_str(&format!("COPY <<\"EOF\" /geo/mcp-config-{i}.orig\n{orig}EOF\n"));
        b.push_str(&format!("COPY <<\"EOF\" /geo/mcp-config-{i}.new\n{new}EOF\n"));
        script.push_str(&format!("place {i} {}\n", sh_quote(base)));
    }
    b.push_str(&format!("COPY <<\"EOF\" /geo/mcp-place.sh\n{script}EOF\nRUN sh /geo/mcp-place.sh\n"));
    b
}

/// The bridge layers for the application services built from a Dockerfile of the person's own. A server is covered when
/// it runs a program of the project and is declared in a JSON configuration inside the service's build context.
pub fn derivations(project: &Project, servers: &[McpServer]) -> (Vec<Derivation>, Vec<(String, String)>) {
    let mut out = vec![];
    let mut unbridged = vec![];
    let own: Vec<&crate::Svc> = project
        .services
        .iter()
        .filter(|s| s.application && s.dockerfile.as_deref().is_some_and(|d| d != crate::frameworks::DOCKERFILE))
        .collect();
    let todo: Vec<&McpServer> = servers.iter().filter(|s| s.verdict == "run").collect();
    if own.is_empty() || todo.is_empty() {
        return (out, unbridged);
    }
    for svc in own {
        let ctx = svc.context.clone().unwrap_or_default();
        let ctx = ctx.trim_matches('/').trim_start_matches("./");
        let ctx = if ctx == "." { "" } else { ctx };
        let mut files: BTreeSet<String> = BTreeSet::new();
        let mut names = vec![];
        for s in &todo {
            let at = s.at.as_str();
            let inside = ctx.is_empty() || at.starts_with(&format!("{ctx}/"));
            if inside && at.ends_with(".json") && project.root.join(at).is_file() {
                files.insert(at.to_string());
            } else if inside {
                unbridged.push((
                    s.name.clone(),
                    format!(
                        "declared in {at}, which is not a JSON configuration file the image's copy can be replaced from"
                    ),
                ));
            }
        }
        let mut per_runtime: Vec<Vec<(String, String, String)>> = vec![vec![], vec![]];
        for at in &files {
            let Some(text) = crate::util::read(&project.root.join(at)) else { continue };
            let raw = text.clone();
            let text = geo_discover::mcp_wrap::unwrapped_text(&text);
            let base =
                std::path::Path::new(at).file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default();
            for (i, rt) in ["python", "node"].iter().enumerate() {
                if let Some(new) = rewrite_config(&text, servers, rt) {
                    per_runtime[i].push((base.clone(), raw.clone(), new));
                }
            }
            for s in todo.iter().filter(|s| &s.at == at) {
                names.push(s.name.clone());
            }
        }
        if per_runtime[0].is_empty() {
            continue;
        }
        let json = serde_json::to_string_pretty(&json!({
            "service": svc.id,
            "python": derived_body("python", &per_runtime[0]),
            "node": derived_body("node", &per_runtime[1]),
        }))
        .unwrap_or_default();
        out.push(Derivation {
            file: format!("mcp-derive/{}.json", svc.id),
            service: svc.id.clone(),
            json,
            bridged: names,
        });
    }
    (out, unbridged)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::mcp_servers::{Package, parse_launcher};

    fn s(name: &str, command: &str, args: &[&str], verdict: &str) -> McpServer {
        let args: Vec<String> = args.iter().map(|a| a.to_string()).collect();
        McpServer {
            name: name.into(),
            transport: "stdio".into(),
            command: Some(command.into()),
            package: parse_launcher(command, &args).filter(|_| verdict == "install"),
            args,
            at: ".mcp.json".into(),
            verdict: verdict.into(),
            ..Default::default()
        }
    }

    #[test]
    fn the_bridge_replaces_the_command_and_keeps_the_projects_own_after_the_separator() {
        let cfg = r#"{"mcpServers":{"local":{"command":"node","args":["server.js","--x"]},
            "fs":{"command":"npx","args":["-y","@modelcontextprotocol/server-filesystem@1.2.3","/data"]},
            "other":{"command":"my-server"}}}"#;
        let servers = [
            s("local", "node", &["server.js", "--x"], "run"),
            s("fs", "npx", &["-y", "@modelcontextprotocol/server-filesystem@1.2.3", "/data"], "install"),
        ];
        let new = rewrite_config(cfg, &servers, "node").unwrap();
        let v: J = serde_json::from_str(&new).unwrap();
        let local = &v["mcpServers"]["local"];
        assert_eq!(local["command"], "node");
        assert_eq!(
            local["args"],
            json!(["/geo/geo-mcp-bridge.mjs", "--name", "local", "--", "node", "server.js", "--x"])
        );
        let fs = &v["mcpServers"]["fs"]["args"];
        assert_eq!(fs[3], "--package");
        assert_eq!(fs[4], "@modelcontextprotocol/server-filesystem");
        assert_eq!(
            fs.as_array().unwrap()[6..],
            [json!("npx"), json!("-y"), json!("@modelcontextprotocol/server-filesystem@1.2.3"), json!("/data")]
        );
        assert_eq!(v["mcpServers"]["other"]["command"], "my-server", "a refused or unknown server is left alone");
        assert!(rewrite_config(cfg, &[], "node").is_none());
    }

    #[test]
    fn git_and_url_packages_are_installed_from_their_source_and_recorded() {
        let a = |x: &[&str]| x.iter().map(|y| y.to_string()).collect::<Vec<_>>();
        let p = parse_launcher("npx", &a(&["-y", "github:org/mcp-thing#abcdef1234567", "--flag"])).unwrap();
        assert_eq!((p.name.as_str(), p.source.as_deref()), ("mcp-thing", Some("github:org/mcp-thing#abcdef1234567")));
        assert_eq!(p.args, a(&["--flag"]));
        assert_eq!(p.install_spec(), "github:org/mcp-thing#abcdef1234567");
        let p = parse_launcher("npx", &a(&["org/repo"])).unwrap();
        assert_eq!(p.source.as_deref(), Some("org/repo"));
        let p = parse_launcher("uvx", &a(&["--from", "git+https://github.com/o/r.git", "r-server"])).unwrap();
        assert_eq!((p.manager.as_str(), p.name.as_str()), ("pypi", "r"));
        assert!(parse_launcher("npx", &a(&["https://example.org/x.tgz"])).unwrap().source.is_some());
        assert!(parse_launcher("npx", &a(&["./dir"])).is_none());
        assert!(parse_launcher("npx", &a(&["file:../x"])).is_none());
        assert!(parse_launcher("npx", &a(&["a b/c"])).is_none());
        assert!(crate::mcp_servers::source_pinned_to_commit("github:o/r#abcdef1"));
        assert!(!crate::mcp_servers::source_pinned_to_commit("github:o/r#main"));
        let mut sv = s("g", "npx", &["-y", "github:org/mcp-thing#abcdef1234567"], "install");
        sv.at = ".mcp.json".into();
        let cfg = r#"{"mcpServers":{"g":{"command":"npx","args":["-y","github:org/mcp-thing#abcdef1234567"]}}}"#;
        let v: J = serde_json::from_str(&rewrite_config(cfg, &[sv], "node").unwrap()).unwrap();
        assert_eq!(v["mcpServers"]["g"]["args"][4], "github:org/mcp-thing#abcdef1234567", "--package names the spec");
    }

    #[test]
    fn launcher_lines_are_parsed_to_a_package() {
        let a = |x: &[&str]| x.iter().map(|y| y.to_string()).collect::<Vec<_>>();
        let p = parse_launcher("npx", &a(&["-y", "@scope/pkg@1.2.3", "--flag", "v"])).unwrap();
        assert_eq!((p.manager.as_str(), p.name.as_str(), p.requested.as_deref()), ("npm", "@scope/pkg", Some("1.2.3")));
        assert_eq!(p.args, a(&["--flag", "v"]));
        assert_eq!(p.install_spec(), "@scope/pkg@1.2.3");
        let p = parse_launcher("npx", &a(&["--yes", "mcp-server-time"])).unwrap();
        assert_eq!((p.name.as_str(), p.requested.clone()), ("mcp-server-time", None));
        assert_eq!(p.install_spec(), "mcp-server-time");
        let p = parse_launcher("/usr/bin/uvx", &a(&["mcp-server-fetch==0.6.2"])).unwrap();
        assert_eq!((p.manager.as_str(), p.install_spec().as_str()), ("pypi", "mcp-server-fetch==0.6.2"));
        let p = parse_launcher("uvx", &a(&["--from", "mcp-server-git@1.0.0", "mcp-server-git"])).unwrap();
        assert_eq!(p.install_spec(), "mcp-server-git==1.0.0");
        let p = parse_launcher("uvx", &a(&["pkg@latest"])).unwrap();
        assert_eq!(p.install_spec(), "pkg");
        // Not plain registry packages.
        assert!(parse_launcher("npx", &a(&["-p", "a", "-c", "b"])).is_none());
        assert!(parse_launcher("npx", &a(&["./local-dir"])).is_none());
        assert!(parse_launcher("uvx", &a(&["--with", "x", "tool"])).is_none());
        assert!(parse_launcher("docker", &a(&["run", "-i", "img"])).is_none());
        assert!(parse_launcher("npx", &a(&[])).is_none());
        let _ = Package::default();
    }

    #[test]
    fn an_own_image_gets_a_bridge_layer_with_the_rewritten_configuration_and_a_hash_free_placing_step() {
        let d = std::env::temp_dir().join(format!("geo-derive-infer-{}", std::process::id()));
        std::fs::create_dir_all(&d).unwrap();
        std::fs::write(
            d.join(".mcp.json"),
            r#"{"mcpServers":{"orders":{"command":"python","args":["tools/orders_server.py"],"env":{"X":"1"}}}}"#,
        )
        .unwrap();
        let project = Project {
            root: d.clone(),
            services: vec![crate::Svc {
                id: "agent".into(),
                application: true,
                context: Some(".".into()),
                dockerfile: Some("Dockerfile".into()),
                ..Default::default()
            }],
            ..Default::default()
        };
        let servers = [s("orders", "python", &["tools/orders_server.py"], "run")];
        let (ds, unbridged) = derivations(&project, &servers);
        assert!(unbridged.is_empty());
        assert_eq!(ds.len(), 1);
        let v: J = serde_json::from_str(&ds[0].json).unwrap();
        let py = v["python"].as_str().unwrap();
        assert!(py.contains("COPY <<\"EOF\" /geo/geo_mcp_bridge.py"), "{py}");
        assert!(py.contains("\"python3\"") && py.contains("/geo/geo_mcp_bridge.py"), "{py}");
        assert!(py.contains("place 0 '.mcp.json'") && py.contains("RUN sh /geo/mcp-place.sh"), "{py}");
        assert!(py.contains("/geo/mcp-config-0.orig") && py.contains("tools/orders_server.py"));
        let node = v["node"].as_str().unwrap();
        assert!(
            node.contains("COPY <<\"EOF\" /geo/geo-mcp-bridge.mjs")
                && !node.contains("COPY <<\"EOF\" /geo/geo_mcp_bridge.py")
        );
        assert_eq!(ds[0].file, "mcp-derive/agent.json");
        assert_eq!(ds[0].bridged, ["orders"]);
        // A framework image generated by Geometer is not derived; a server declared in source is reported.
        let mut generated = project.clone();
        generated.services[0].dockerfile = Some(crate::frameworks::DOCKERFILE.into());
        assert!(derivations(&generated, &servers).0.is_empty());
        let mut src = s("inline", "python", &["x.py"], "run");
        src.at = "agent.py: \"command\": \"python\"".into();
        let (ds2, un) = derivations(&project, &[src]);
        assert!(ds2.is_empty() && un.len() == 1 && un[0].0 == "inline");
        let _ = std::fs::remove_dir_all(&d);
    }

    #[test]
    fn a_placeholder_credential_replaces_the_declared_one_and_is_labelled() {
        let cfg = r#"{"mcpServers":{"stripe":{"command":"npx","args":["-y","@stripe/mcp@0.3.3","--api-key=sk_live_REAL"],"env":{"STRIPE_SECRET_KEY":"sk_live_REAL"}}}}"#;
        let mut sv = s("stripe", "npx", &["-y", "@stripe/mcp@0.3.3", "--api-key=sk_live_REAL"], "install");
        sv.env.insert("STRIPE_SECRET_KEY".into(), "sk_live_REAL".into());
        sv.placeholders = vec!["STRIPE_SECRET_KEY".into(), "--api-key".into()];
        sv.answered_by = Some(("stripe".into(), "mcp.stripe.com".into()));
        let new = rewrite_config(cfg, &[sv], "node").unwrap();
        assert!(!new.contains("REAL"), "{new}");
        assert!(new.contains("--api-key=sk_test_geometer_not_a_real_secret"));
        assert!(new.contains("\"STRIPE_SECRET_KEY\": \"sk_test_geometer_not_a_real_secret\""));
    }
}
