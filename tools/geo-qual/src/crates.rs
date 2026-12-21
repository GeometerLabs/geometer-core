//! Crate inputs (ADR-0066): a case that names the workspace crates it builds (`crates = [...]`) goes stale when
//! something those crates compile changes, and not when an unrelated crate or dependency does.
//!
//! The closure starts at the named crates and follows `Cargo.lock`'s edges, but only the edges the member's own
//! manifest declares for that position: all kinds (normal, build, dev) for a named crate, normal and build for a crate
//! reached from it (another crate's dev-dependencies are not compiled into this case). External packages are
//! followed through the lock to the end. The case's inputs then add, beyond its own `inputs`:
//!
//! * a named crate's whole directory (its tests are part of the case);
//! * every other member's `Cargo.toml`, `build.rs` and `src/`;
//! * every file a scanned source embeds with `include_str!`, `include_bytes!` or `#[path]`, wherever it lives,
//!   except those the member declares `opaque` (embedded as an identity value only, never read as behaviour);
//! * what a member's `[package.metadata.geo-qual]` declares: `inputs` its build script reads, `builds` crates its
//!   build script compiles (followed like dependencies);
//! * `rust-toolchain.toml` and `.cargo/`;
//! * one line per external package in the closure (name, version, source, checksum), the closure's member names,
//!   and the root `Cargo.toml` without what cannot change these builds: the member list, the release number and
//!   `[workspace.dependencies]` entries no crate of the closure uses.
//!
//! A member with a build script must say what the script reads (an empty table is an answer); an embed the scanner
//! does not recognise is an error, never skipped.

use anyhow::{Context, Result, bail};
use std::collections::{BTreeMap, BTreeSet};
use std::path::{Component, Path, PathBuf};
use std::process::Command;
use std::sync::{Arc, Mutex, OnceLock};

#[derive(Debug, Default)]
struct Meta {
    builds: Vec<String>,
    inputs: Vec<String>,
    opaque: Vec<String>,
}

#[derive(Debug)]
struct Member {
    dir: String,
    /// Package names of [dependencies] and [build-dependencies] (any target).
    normal: BTreeSet<String>,
    /// Package names of [dev-dependencies] (any target).
    dev: BTreeSet<String>,
    has_build_script: bool,
    meta: Option<Meta>,
    /// Embedded files (repo-relative) of `src/` and `build.rs`, and of every source in the directory.
    src_embeds: BTreeSet<String>,
    all_embeds: BTreeSet<String>,
}

#[derive(Debug, Clone)]
struct LockPkg {
    name: String,
    version: String,
    source: Option<String>,
    checksum: Option<String>,
    deps: Vec<String>,
}

#[derive(Debug)]
pub struct Workspace {
    members: BTreeMap<String, Member>,
    lock: Vec<LockPkg>,
    root_manifest: toml::Table,
}

#[derive(Debug, PartialEq)]
pub struct Closure {
    pub roots: BTreeSet<String>,
    pub members: BTreeSet<String>,
    /// Indexes into the lock of the external packages.
    external: BTreeSet<usize>,
}

/// The workspace of `root`, read once per process (a check digests every case against the same tree).
pub fn workspace(root: &Path) -> Result<Arc<Workspace>> {
    static CACHE: OnceLock<Mutex<BTreeMap<PathBuf, Arc<Workspace>>>> = OnceLock::new();
    let mut c = CACHE.get_or_init(Default::default).lock().unwrap();
    if let Some(w) = c.get(root) {
        return Ok(w.clone());
    }
    let w = Arc::new(Workspace::load(root)?);
    c.insert(root.to_path_buf(), w.clone());
    Ok(w)
}

fn str_list(t: &toml::Table, key: &str, ctx: &str) -> Result<Vec<String>> {
    match t.get(key) {
        None => Ok(vec![]),
        Some(toml::Value::Array(a)) => a
            .iter()
            .map(|v| v.as_str().map(str::to_owned).with_context(|| format!("{ctx}: {key} must list strings")))
            .collect(),
        Some(_) => bail!("{ctx}: {key} must be a list of strings"),
    }
}

/// Lexically normalise `base/rel` and make it relative to `root`; None if it leaves the repository.
fn repo_rel(root: &Path, base: &Path, rel: &str) -> Option<String> {
    let mut out = PathBuf::new();
    for c in base.join(rel.trim_start_matches('/')).components() {
        match c {
            Component::ParentDir => {
                if !out.pop() {
                    return None;
                }
            }
            Component::CurDir => {}
            other => out.push(other),
        }
    }
    let rel = out.strip_prefix(root).ok()?.to_string_lossy().into_owned();
    (!rel.is_empty()).then_some(rel)
}

/// Literal paths embedded by one Rust source file, resolved against the repository root. `file` is repo-relative;
/// `crate_dir` is the member directory (for `concat!(env!("CARGO_MANIFEST_DIR"), "...")`).
pub fn scan_embeds(root: &Path, file: &str, text: &str, crate_dir: &str) -> Result<Vec<String>> {
    let here = root.join(file).parent().map(Path::to_path_buf).unwrap_or_else(|| root.to_path_buf());
    let manifest_dir = root.join(crate_dir);
    let mut out = Vec::new();
    for (n, line) in text.lines().enumerate() {
        let code = line.split("//").next().unwrap_or("");
        let at = |what: &str| format!("{file}:{}: {what}", n + 1);
        for mac in ["include_str!(", "include_bytes!("] {
            let mut rest = code;
            while let Some(i) = rest.find(mac) {
                let pos = code.len() - rest.len() + i;
                let arg = rest[i + mac.len()..].trim_start();
                rest = &rest[i + mac.len()..];
                if in_string(code, pos) {
                    continue; // text about an embed (a test's fixture), not an embed
                }
                let (base, lit) = if let Some(a) = arg.strip_prefix('"') {
                    (&here, a)
                } else if let Some(a) = arg.strip_prefix("concat!(env!(\"CARGO_MANIFEST_DIR\"),") {
                    let a = a.trim_start();
                    let Some(a) = a.strip_prefix('"') else { bail!(at("an embed geo-qual cannot read")) };
                    (&manifest_dir, a)
                } else if arg.starts_with("concat!(env!(\"OUT_DIR\")") {
                    continue; // build output: covered by the build script's declared inputs
                } else {
                    bail!(at(
                        "an embed geo-qual cannot read (use a literal path or declare it in [package.metadata.geo-qual])"
                    ));
                };
                let Some(end) = lit.find('"') else { bail!(at("an embed geo-qual cannot read")) };
                let Some(p) = repo_rel(root, base, &lit[..end]) else { bail!(at("an embed outside the repository")) };
                out.push(p);
            }
        }
        if let Some(i) = code.find("#[path = \"").filter(|i| !in_string(code, *i)) {
            let lit = &code[i + 10..];
            let Some(end) = lit.find('"') else { bail!(at("an unreadable #[path]")) };
            let Some(p) = repo_rel(root, &here, &lit[..end]) else { bail!(at("a #[path] outside the repository")) };
            out.push(p);
        }
    }
    Ok(out)
}

/// Whether byte `at` of a line of code is inside a string literal (an odd number of unescaped quotes before it).
fn in_string(code: &str, at: usize) -> bool {
    let b = code.as_bytes();
    (0..at).filter(|&i| b[i] == b'"' && (i == 0 || b[i - 1] != b'\\')).count() % 2 == 1
}

fn ls_files(root: &Path, specs: &[String]) -> Result<Vec<String>> {
    let mut args = vec!["ls-files", "-co", "--exclude-standard", "--"];
    args.extend(specs.iter().map(String::as_str));
    let out = Command::new("git").current_dir(root).args(&args).output().context("git ls-files")?;
    anyhow::ensure!(out.status.success(), "git ls-files failed: {}", String::from_utf8_lossy(&out.stderr));
    Ok(String::from_utf8(out.stdout)?.lines().map(str::to_owned).collect())
}

fn dep_names(m: &toml::Table, ws_deps: &toml::Table, kinds: &[&str]) -> BTreeSet<String> {
    let mut tables = vec![m];
    if let Some(toml::Value::Table(t)) = m.get("target") {
        tables.extend(t.values().filter_map(|v| v.as_table()));
    }
    let mut out = BTreeSet::new();
    for t in tables {
        for k in kinds {
            let Some(deps) = t.get(*k).and_then(|v| v.as_table()) else { continue };
            for (key, spec) in deps {
                let renamed = spec.get("package").and_then(|p| p.as_str()).or_else(|| {
                    spec.get("workspace")
                        .and_then(|w| w.as_bool())
                        .filter(|w| *w)
                        .and_then(|_| ws_deps.get(key)?.get("package")?.as_str())
                });
                out.insert(renamed.unwrap_or(key).to_owned());
            }
        }
    }
    out
}

impl Workspace {
    pub fn load(root: &Path) -> Result<Workspace> {
        let root_manifest: toml::Table = std::fs::read_to_string(root.join("Cargo.toml"))
            .context("reading Cargo.toml")?
            .parse()
            .context("parsing Cargo.toml")?;
        let ws = root_manifest.get("workspace").and_then(|w| w.as_table()).context("Cargo.toml has no [workspace]")?;
        let ws_deps = ws.get("dependencies").and_then(|d| d.as_table()).cloned().unwrap_or_default();
        let dirs = str_list(ws, "members", "Cargo.toml [workspace]")?;
        if let Some(g) = dirs.iter().find(|d| d.contains(['*', '?', '['])) {
            bail!("workspace member {g}: globs are not supported by geo-qual; list members by path");
        }
        let files = ls_files(root, &dirs)?;
        let mut members = BTreeMap::new();
        for dir in dirs {
            let m: toml::Table = std::fs::read_to_string(root.join(&dir).join("Cargo.toml"))
                .with_context(|| format!("reading {dir}/Cargo.toml"))?
                .parse()
                .with_context(|| format!("parsing {dir}/Cargo.toml"))?;
            let pkg = m.get("package").and_then(|p| p.as_table()).with_context(|| format!("{dir}: no [package]"))?;
            let name = pkg.get("name").and_then(|n| n.as_str()).with_context(|| format!("{dir}: no package name"))?;
            let meta = match pkg.get("metadata").and_then(|m| m.get("geo-qual")) {
                None => None,
                Some(toml::Value::Table(t)) => {
                    let ctx = format!("{dir}/Cargo.toml [package.metadata.geo-qual]");
                    if let Some(k) = t.keys().find(|k| !["builds", "inputs", "opaque", "why"].contains(&k.as_str())) {
                        bail!("{ctx}: unknown key {k}");
                    }
                    Some(Meta {
                        builds: str_list(t, "builds", &ctx)?,
                        inputs: str_list(t, "inputs", &ctx)?,
                        opaque: str_list(t, "opaque", &ctx)?,
                    })
                }
                Some(_) => bail!("{dir}/Cargo.toml: [package.metadata.geo-qual] must be a table"),
            };
            let prefix = format!("{dir}/");
            let (mut src_embeds, mut all_embeds) = (BTreeSet::new(), BTreeSet::new());
            for f in files.iter().filter(|f| f.starts_with(&prefix) && f.ends_with(".rs")) {
                let Ok(text) = std::fs::read_to_string(root.join(f)) else { continue };
                let found = scan_embeds(root, f, &text, &dir)?;
                let rel = &f[prefix.len()..];
                if rel.starts_with("src/") || rel == "build.rs" {
                    src_embeds.extend(found.iter().cloned());
                }
                all_embeds.extend(found);
            }
            if let Some(meta) = &meta {
                for o in &meta.opaque {
                    src_embeds.remove(o);
                    all_embeds.remove(o);
                }
            }
            let has_build_script = pkg.get("build").and_then(|b| b.as_str()).is_some()
                || files.iter().any(|f| *f == format!("{dir}/build.rs"));
            let member = Member {
                normal: dep_names(&m, &ws_deps, &["dependencies", "build-dependencies"]),
                dev: dep_names(&m, &ws_deps, &["dev-dependencies"]),
                dir: dir.clone(),
                has_build_script,
                meta,
                src_embeds,
                all_embeds,
            };
            if members.insert(name.to_owned(), member).is_some() {
                bail!("two workspace members are named {name}");
            }
        }
        let lock: toml::Table = std::fs::read_to_string(root.join("Cargo.lock"))
            .context("reading Cargo.lock")?
            .parse()
            .context("parsing Cargo.lock")?;
        let mut pkgs = Vec::new();
        for p in lock.get("package").and_then(|p| p.as_array()).context("Cargo.lock lists no packages")? {
            let s = |k: &str| p.get(k).and_then(|v| v.as_str()).map(str::to_owned);
            pkgs.push(LockPkg {
                name: s("name").context("Cargo.lock: a package without a name")?,
                version: s("version").context("Cargo.lock: a package without a version")?,
                source: s("source"),
                checksum: s("checksum"),
                deps: p
                    .get("dependencies")
                    .and_then(|d| d.as_array())
                    .map(|a| a.iter().filter_map(|v| v.as_str().map(str::to_owned)).collect())
                    .unwrap_or_default(),
            });
        }
        Ok(Workspace { members, lock: pkgs, root_manifest })
    }

    /// The lock entry a dependency string names: `name`, `name version` or `name version (source)`.
    fn resolve(&self, dep: &str) -> Result<usize> {
        let mut it = dep.splitn(3, ' ');
        let name = it.next().unwrap_or("");
        let version = it.next();
        let source = it.next().map(|s| s.trim_start_matches('(').trim_end_matches(')'));
        let hits: Vec<usize> = (0..self.lock.len())
            .filter(|&i| {
                let p = &self.lock[i];
                p.name == name
                    && version.is_none_or(|v| p.version == v)
                    && source.is_none_or(|s| p.source.as_deref() == Some(s))
            })
            .collect();
        match hits.as_slice() {
            [i] => Ok(*i),
            [] => bail!("Cargo.lock: dependency {dep} has no package entry"),
            _ => bail!("Cargo.lock: dependency {dep} is ambiguous"),
        }
    }

    fn member_lock(&self, name: &str) -> Result<usize> {
        (0..self.lock.len())
            .find(|&i| self.lock[i].name == name && self.lock[i].source.is_none())
            .with_context(|| format!("workspace crate {name} is not in Cargo.lock"))
    }

    pub fn closure(&self, roots: &[String]) -> Result<Closure> {
        let mut c = Closure { roots: BTreeSet::new(), members: BTreeSet::new(), external: BTreeSet::new() };
        let mut stack: Vec<(String, bool)> = Vec::new();
        for r in roots {
            anyhow::ensure!(self.members.contains_key(r), "crate {r} is not a workspace member");
            c.roots.insert(r.clone());
            stack.push((r.clone(), true));
        }
        let mut ext_stack = Vec::new();
        while let Some((name, is_root)) = stack.pop() {
            if !c.members.insert(name.clone()) {
                continue;
            }
            let m = &self.members[&name];
            if m.has_build_script && m.meta.is_none() {
                bail!(
                    "crate {name} has a build script: say what it reads and builds in {}/Cargo.toml \
                     [package.metadata.geo-qual] (an empty table if nothing)",
                    m.dir
                );
            }
            for b in m.meta.iter().flat_map(|x| &x.builds) {
                anyhow::ensure!(
                    self.members.contains_key(b),
                    "crate {name} declares builds = {b}, not a workspace member"
                );
                stack.push((b.clone(), false));
            }
            for d in &self.lock[self.member_lock(&name)?].deps {
                let i = self.resolve(d)?;
                let p = &self.lock[i];
                if !(m.normal.contains(&p.name) || (is_root && m.dev.contains(&p.name))) {
                    continue;
                }
                if p.source.is_none() {
                    anyhow::ensure!(
                        self.members.contains_key(&p.name),
                        "path dependency {} is not a workspace member",
                        p.name
                    );
                    stack.push((p.name.clone(), false));
                } else {
                    ext_stack.push(i);
                }
            }
        }
        while let Some(i) = ext_stack.pop() {
            if !c.external.insert(i) {
                continue;
            }
            for d in &self.lock[i].deps {
                let j = self.resolve(d)?;
                if self.lock[j].source.is_some() {
                    ext_stack.push(j);
                }
            }
        }
        Ok(c)
    }

    /// Pathspecs the closure adds to a case's own inputs.
    pub fn paths(&self, c: &Closure) -> Vec<String> {
        let mut out: BTreeSet<String> = ["rust-toolchain.toml".to_owned(), ".cargo".to_owned()].into();
        for name in &c.members {
            let m = &self.members[name];
            if c.roots.contains(name) {
                out.insert(m.dir.clone());
                out.extend(m.all_embeds.iter().cloned());
            } else {
                for f in ["Cargo.toml", "build.rs", "src"] {
                    out.insert(format!("{}/{f}", m.dir));
                }
                out.extend(m.src_embeds.iter().cloned());
            }
            out.extend(m.meta.iter().flat_map(|x| x.inputs.iter().cloned()));
        }
        out.into_iter().collect()
    }

    /// Lines folded into the digest after the files: external packages, member names, the root manifest's part
    /// that can change these builds.
    pub fn fingerprint(&self, c: &Closure) -> Result<Vec<String>> {
        let mut lines: Vec<String> = c
            .external
            .iter()
            .map(|&i| {
                let p = &self.lock[i];
                format!(
                    "ext {} {} {} {}",
                    p.name,
                    p.version,
                    p.source.as_deref().unwrap_or("-"),
                    p.checksum.as_deref().unwrap_or("-")
                )
            })
            .collect();
        lines.sort();
        lines.push(format!("members {}", c.members.iter().cloned().collect::<Vec<_>>().join(" ")));
        let used: BTreeSet<&str> = c
            .members
            .iter()
            .map(String::as_str)
            .chain(c.external.iter().map(|&i| self.lock[i].name.as_str()))
            .collect();
        let mut m = self.root_manifest.clone();
        if let Some(toml::Value::Table(ws)) = m.get_mut("workspace") {
            ws.remove("members");
            ws.remove("exclude");
            if let Some(toml::Value::Table(p)) = ws.get_mut("package") {
                p.remove("version");
            }
            if let Some(toml::Value::Table(d)) = ws.get_mut("dependencies") {
                d.retain(|k, v| used.contains(v.get("package").and_then(|p| p.as_str()).unwrap_or(k)));
            }
        }
        lines.push(format!("manifest {}", serde_json::to_string(&m)?));
        Ok(lines)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sh(dir: &Path, cmd: &str) {
        assert!(Command::new("/bin/sh").arg("-c").arg(cmd).current_dir(dir).status().unwrap().success(), "{cmd}");
    }

    fn write(root: &Path, rel: &str, text: &str) {
        let p = root.join(rel);
        std::fs::create_dir_all(p.parent().unwrap()).unwrap();
        std::fs::write(p, text).unwrap();
    }

    const LOCK: &str = r#"version = 4

[[package]]
name = "a"
version = "0.1.0"
dependencies = ["b", "dev1", "ext1"]

[[package]]
name = "b"
version = "0.1.0"
dependencies = ["ext2 1.0.0", "c"]

[[package]]
name = "c"
version = "0.1.0"
dependencies = ["ext3"]

[[package]]
name = "ext1"
version = "1.0.0"
source = "registry+https://github.com/rust-lang/crates.io-index"
checksum = "aa"
dependencies = ["ext4"]

[[package]]
name = "ext2"
version = "1.0.0"
source = "registry+https://github.com/rust-lang/crates.io-index"
checksum = "bb"

[[package]]
name = "ext2"
version = "2.0.0"
source = "registry+https://github.com/rust-lang/crates.io-index"
checksum = "b2"

[[package]]
name = "ext3"
version = "1.0.0"
source = "registry+https://github.com/rust-lang/crates.io-index"
checksum = "cc"

[[package]]
name = "ext4"
version = "1.0.0"
source = "registry+https://github.com/rust-lang/crates.io-index"
checksum = "dd"

[[package]]
name = "dev1"
version = "1.0.0"
source = "registry+https://github.com/rust-lang/crates.io-index"
checksum = "ee"
"#;

    const B_PLAIN: &str = "[package]\nname = \"b\"\nversion.workspace = true\n\n[dependencies]\next2 = \"1\"\n\n[dev-dependencies]\nc = { path = \"../c\" }\n";
    const B_OPAQUE: &str = "[package]\nname = \"b\"\nversion.workspace = true\nmetadata.geo-qual = { opaque = [\"Cargo.lock\"], why = \"an identity value\" }\n\n[dependencies]\next2 = \"1\"\n\n[dev-dependencies]\nc = { path = \"../c\" }\n";

    /// a depends on b and ext1 and dev-depends on dev1; b depends on ext2 1.0 and dev-depends on c; c depends on ext3.
    fn fixture() -> tempfile::TempDir {
        let t = tempfile::tempdir().unwrap();
        let d = t.path();
        write(
            d,
            "Cargo.toml",
            "[workspace]\nmembers = [\"a\", \"b\", \"c\"]\n\n[workspace.package]\nversion = \"0.1.0\"\nedition = \"2024\"\n\n[workspace.dependencies]\next1 = \"1\"\nother = \"9\"\n\n[profile.dev]\ndebug = 1\n",
        );
        write(
            d,
            "a/Cargo.toml",
            "[package]\nname = \"a\"\nversion.workspace = true\n\n[dependencies]\nb = { path = \"../b\" }\next1.workspace = true\n\n[dev-dependencies]\ndev1 = \"1\"\n",
        );
        write(d, "a/src/lib.rs", "pub const X: &str = include_str!(\"../../data/x.txt\");\n");
        write(d, "a/tests/t.rs", "#[path = \"../../shared/s.rs\"]\nmod s;\n");
        write(d, "b/Cargo.toml", B_PLAIN);
        write(
            d,
            "b/src/lib.rs",
            "// include_str!(\"commented/out.txt\")\nconst L: &[u8] = include_bytes!(concat!(env!(\"CARGO_MANIFEST_DIR\"), \"/../Cargo.lock\"));\n",
        );
        write(d, "b/tests/t.rs", "#[test] fn t() {}\n");
        write(d, "c/Cargo.toml", "[package]\nname = \"c\"\nversion.workspace = true\n\n[dependencies]\next3 = \"1\"\n");
        write(d, "c/src/lib.rs", "");
        write(d, "data/x.txt", "x");
        write(d, "shared/s.rs", "");
        write(d, "unrelated/u.txt", "u");
        write(d, "Cargo.lock", LOCK);
        write(d, "rust-toolchain.toml", "[toolchain]\nchannel = \"1.96.1\"\n");
        sh(d, "git init -q && git add -A");
        t
    }

    fn digest(d: &Path, crates: &[&str]) -> String {
        let crates: Vec<String> = crates.iter().map(|s| s.to_string()).collect();
        crate::digest::inputs_digest_uncached(d, &["unrelated".to_owned()], &crates).unwrap()
    }

    fn edit(d: &Path, rel: &str, text: &str) {
        write(d, rel, text);
        sh(d, "git add -A");
    }

    #[test]
    fn closure_follows_dev_edges_of_named_crates_only() {
        let t = fixture();
        let w = Workspace::load(t.path()).unwrap();
        let ext = |c: &Closure| -> BTreeSet<String> {
            c.external.iter().map(|&i| format!("{} {}", w.lock[i].name, w.lock[i].version)).collect()
        };
        // b's dev-dependency on c is not compiled into a's tests; ext2 2.0.0 is nobody's.
        let a = w.closure(&["a".into()]).unwrap();
        assert_eq!(a.members, ["a", "b"].map(String::from).into());
        assert_eq!(ext(&a), ["dev1 1.0.0", "ext1 1.0.0", "ext2 1.0.0", "ext4 1.0.0"].map(String::from).into());
        let b = w.closure(&["b".into()]).unwrap();
        assert_eq!(b.members, ["b", "c"].map(String::from).into(), "a named crate's dev-dependencies are followed");
        assert_eq!(ext(&b), ["ext2 1.0.0", "ext3 1.0.0"].map(String::from).into());
        assert!(w.closure(&["nope".into()]).is_err());
    }

    #[test]
    fn a_dependency_outside_the_closure_does_not_stale_the_case() {
        let t = fixture();
        let d = t.path();
        // b embeds the whole lock (as geo-host does); declare it opaque so only the closure's entries count.
        edit(d, "b/Cargo.toml", B_OPAQUE);
        let (a, c) = (digest(d, &["a"]), digest(d, &["c"]));
        // ext2 2.0.0 belongs to no crate of either closure.
        edit(d, "Cargo.lock", &LOCK.replace("checksum = \"b2\"", "checksum = \"b3\""));
        assert_eq!(digest(d, &["a"]), a);
        // ext2 1.0.0 is a's (through b), not c's.
        edit(d, "Cargo.lock", &LOCK.replace("checksum = \"bb\"", "checksum = \"bx\""));
        assert_ne!(digest(d, &["a"]), a);
        assert_eq!(digest(d, &["c"]), c);
    }

    #[test]
    fn the_release_number_and_member_list_do_not_stale_but_profiles_do() {
        let t = fixture();
        let d = t.path();
        let a = digest(d, &["a"]);
        let root = std::fs::read_to_string(d.join("Cargo.toml")).unwrap();
        edit(d, "Cargo.toml", &root.replace("version = \"0.1.0\"", "version = \"0.2.0\""));
        assert_eq!(digest(d, &["a"]), a, "a version bump alone");
        write(d, "d/Cargo.toml", "[package]\nname = \"d\"\nversion.workspace = true\n");
        write(d, "d/src/lib.rs", "");
        edit(d, "b/Cargo.toml", B_OPAQUE);
        let a_opaque = digest(d, &["a"]);
        edit(d, "Cargo.lock", &format!("{LOCK}\n[[package]]\nname = \"d\"\nversion = \"0.1.0\"\n"));
        edit(d, "Cargo.toml", &root.replace("\"c\"]", "\"c\", \"d\"]"));
        assert!(Workspace::load(d).unwrap().members.contains_key("d"));
        assert_eq!(digest(d, &["a"]), a_opaque, "a new workspace member that a does not use");
        edit(d, "Cargo.lock", LOCK);
        edit(d, "b/Cargo.toml", B_PLAIN);
        edit(d, "Cargo.toml", &root.replace("other = \"9\"", "other = \"10\""));
        assert_eq!(digest(d, &["a"]), a, "a workspace dependency no crate of the closure uses");
        edit(d, "Cargo.toml", &root.replace("ext1 = \"1\"", "ext1 = { version = \"1\", features = [\"f\"] }"));
        assert_ne!(digest(d, &["a"]), a, "a feature of a dependency the closure uses");
        edit(d, "Cargo.toml", &root.replace("debug = 1", "debug = 2"));
        assert_ne!(digest(d, &["a"]), a, "a profile");
        edit(d, "Cargo.toml", &root);
        edit(d, "rust-toolchain.toml", "[toolchain]\nchannel = \"1.97.0\"\n");
        assert_ne!(digest(d, &["a"]), a, "the toolchain");
    }

    #[test]
    fn sources_of_the_closure_stale_and_tests_of_other_crates_do_not() {
        let t = fixture();
        let d = t.path();
        let a = digest(d, &["a"]);
        edit(d, "b/tests/t.rs", "#[test] fn t2() {}\n");
        assert_eq!(digest(d, &["a"]), a, "a test of a crate a only depends on");
        edit(
            d,
            "b/src/lib.rs",
            "// changed\nconst L: &[u8] = include_bytes!(concat!(env!(\"CARGO_MANIFEST_DIR\"), \"/../Cargo.lock\"));\n",
        );
        let a2 = digest(d, &["a"]);
        assert_ne!(a2, a, "the source of a dependency");
        edit(d, "a/tests/t.rs", "#[path = \"../../shared/s.rs\"]\nmod s;\n// more\n");
        let a3 = digest(d, &["a"]);
        assert_ne!(a3, a2, "a test of the named crate");
        edit(d, "data/x.txt", "y");
        let a4 = digest(d, &["a"]);
        assert_ne!(a4, a3, "a file the named crate embeds from outside its directory");
        edit(d, "shared/s.rs", "// s\n");
        assert_ne!(digest(d, &["a"]), a4, "a #[path] module outside the directory");
    }

    #[test]
    fn an_embedded_lock_is_an_input_unless_declared_opaque() {
        let t = fixture();
        let d = t.path();
        let w = Workspace::load(d).unwrap();
        assert!(w.members["b"].src_embeds.contains("Cargo.lock"));
        assert!(!w.members["b"].src_embeds.contains("b/commented/out.txt"), "comments are not scanned");
        let a = digest(d, &["a"]);
        edit(d, "Cargo.lock", &LOCK.replace("checksum = \"b2\"", "checksum = \"b3\""));
        assert_ne!(digest(d, &["a"]), a, "an embedded file is an input, whatever it is");
        edit(d, "b/Cargo.toml", B_OPAQUE);
        let w = Workspace::load(d).unwrap();
        assert!(!w.members["b"].src_embeds.contains("Cargo.lock"));
        let a = digest(d, &["a"]);
        edit(d, "Cargo.lock", &LOCK.replace("checksum = \"b2\"", "checksum = \"b4\""));
        assert_eq!(digest(d, &["a"]), a, "an opaque embed is not");
    }

    #[test]
    fn a_build_script_must_say_what_it_reads_and_builds() {
        let t = fixture();
        let d = t.path();
        edit(d, "c/build.rs", "fn main() {}\n");
        let w = Workspace::load(d).unwrap();
        let e = w.closure(&["b".into()]).unwrap_err().to_string();
        assert!(e.contains("crate c has a build script"), "{e}");
        edit(
            d,
            "c/Cargo.toml",
            "[package]\nname = \"c\"\nversion.workspace = true\n\n[package.metadata.geo-qual]\nbuilds = [\"b\"]\ninputs = [\"data/x.txt\"]\n\n[dependencies]\next3 = \"1\"\n",
        );
        let w = Workspace::load(d).unwrap();
        let c = w.closure(&["c".into()]).unwrap();
        assert_eq!(c.members, ["b", "c"].map(String::from).into(), "the crate the build script builds is followed");
        assert!(w.paths(&c).contains(&"data/x.txt".to_owned()));
    }

    #[test]
    fn an_unreadable_embed_is_an_error() {
        let root = Path::new("/r");
        let e = scan_embeds(root, "x/src/lib.rs", "const A: &str = include_str!(some_macro!());", "x").unwrap_err();
        assert!(e.to_string().contains("x/src/lib.rs:1"), "{e}");
        assert!(scan_embeds(root, "x/src/lib.rs", "include_str!(\"../../../../etc/passwd\")", "x").is_err());
        let about = "let t = \"include_str!(not_a_path!())\";";
        assert_eq!(scan_embeds(root, "x/src/lib.rs", about, "x").unwrap(), Vec::<String>::new(), "text in a string");
        let ok = scan_embeds(
            root,
            "x/src/a/b.rs",
            "include_str!(\"../c.txt\") include_bytes!(concat!(env!(\"OUT_DIR\"), \"/g\"))",
            "x",
        );
        assert_eq!(ok.unwrap(), vec!["x/src/c.txt".to_owned()]);
    }
}
