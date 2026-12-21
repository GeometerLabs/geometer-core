//! Derived images: a person's own application image plus Geometer's stdio MCP bridge (real-agents D28).
//!
//! An image the person wrote is built as it is. When the project declares stdio MCP servers that run in it, a thin
//! second image is built `FROM` that image's id (so the base is pinned by digest): the bridge script, the tool world's
//! address and the rewritten MCP configuration are added (the project's files are not changed). It needs `python3` or
//! `node` in the image, found by running `--version` with no network; an image with neither keeps the plain build and
//! the reason is recorded. The derived image is owned like any built image and is removed at teardown.

use crate::runtime::{Env, dk};
use anyhow::Result;
use std::path::PathBuf;

/// The two bodies the inference writes (`mcp-derive/<service>.json`): the lines added after `FROM`, one per bridge runtime.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct DeriveSpec {
    pub python: String,
    pub node: String,
}

impl DeriveSpec {
    /// Read the file the inference wrote.
    pub fn load(path: &std::path::Path) -> Option<DeriveSpec> {
        let v: serde_json::Value = serde_json::from_slice(&std::fs::read(path).ok()?).ok()?;
        Some(DeriveSpec { python: v["python"].as_str()?.into(), node: v["node"].as_str()?.into() })
    }
}

/// The Dockerfile of the derived image. `base` is an image id (`sha256:...`), `user` the base's configured user
/// (restored after the steps that need root).
pub fn dockerfile_text(base: &str, user: &str, body: &str) -> String {
    let mut t = format!("FROM {base}\nUSER root\n{body}");
    if !t.ends_with('\n') {
        t.push('\n');
    }
    if !user.is_empty() {
        t.push_str(&format!("USER {user}\n"));
    }
    t
}

/// What the placing step wrote (`placed <path>` / `missing <file>`): (placed, missing).
pub fn placed(report: &str) -> (Vec<String>, Vec<String>) {
    let mut p = vec![];
    let mut m = vec![];
    for l in report.lines() {
        if let Some(x) = l.strip_prefix("placed ") {
            p.push(x.trim().to_string());
        } else if let Some(x) = l.strip_prefix("missing ") {
            m.push(x.trim().to_string());
        }
    }
    (p, m)
}

impl Env {
    fn has_program(&self, image: &str, program: &str) -> bool {
        let mut a: Vec<String> = vec!["run".into(), "--rm".into(), "--network".into(), "none".into()];
        a.extend(self.label_args("env-probe"));
        a.extend(["--entrypoint".into(), program.into(), image.into(), "--version".into()]);
        dk(&a.iter().map(String::as_str).collect::<Vec<_>>()).is_ok()
    }

    /// Build the derived image of service `id` over the built image `tag` and use it in its place; or keep `tag` and
    /// record why not in `state.derived`. Never fails the provisioning: the plain image is what runs then.
    pub(crate) fn derive(&mut self, id: &str, tag: &str, spec: &DeriveSpec, log: &dyn Fn(&str)) {
        let outcome = self.derive_inner(id, tag, spec, log).unwrap_or_else(|e| format!("not bridged: {e:#}"));
        log(&format!("MCP bridge in {id}: {outcome}"));
        self.state.derived.insert(id.to_string(), outcome);
    }

    fn derive_inner(&mut self, id: &str, tag: &str, spec: &DeriveSpec, log: &dyn Fn(&str)) -> Result<String> {
        let base = dk(&["image", "inspect", "-f", "{{.Id}}", tag])?.trim().to_string();
        let user = dk(&["image", "inspect", "-f", "{{.Config.User}}", tag]).unwrap_or_default().trim().to_string();
        let (runtime, body) = if self.has_program(&base, "python3") {
            ("python3", &spec.python)
        } else if self.has_program(&base, "node") {
            ("node", &spec.node)
        } else {
            return Ok("not bridged: the image has neither python3 nor node, so Geometer's bridge cannot run in it; the MCP servers in it run as they are and their calls are not observed".into());
        };
        let dir = PathBuf::from(&self.state.snapshot_dir).join(format!(".geo-derive-{id}"));
        std::fs::create_dir_all(&dir)?;
        let derived = format!("geo-img-{}-{}-mcp:local", self.state.instance, id);
        let mut built = false;
        let mut last = String::new();
        // BuildKit does not take an image id as a base (it looks for a registry image of that name), so the base is the
        // instance-unique tag; its id is read before and after, and is the digest the outcome records.
        let df = dir.join("Dockerfile");
        std::fs::write(&df, dockerfile_text(tag, &user, body))?;
        let mut a: Vec<String> = vec!["build".into(), "-q".into(), "-t".into(), derived.clone()];
        a.extend(self.label_args("env-image"));
        a.extend(["--label".into(), format!("geometer.base={base}")]);
        a.extend(["-f".into(), df.to_string_lossy().into(), dir.to_string_lossy().into()]);
        log(&format!("building the MCP bridge layer over {id} ({base})"));
        match dk(&a.iter().map(String::as_str).collect::<Vec<_>>()) {
            Ok(_) => built = true,
            Err(e) => last = format!("{e:#}"),
        }
        if built && dk(&["image", "inspect", "-f", "{{.Id}}", tag]).map(|x| x.trim() != base).unwrap_or(true) {
            let _ = dk(&["rmi", "-f", &derived]);
            anyhow::bail!("the base image changed while the bridge layer was built");
        }
        if !built {
            anyhow::bail!("the bridge layer could not be built ({})", last.lines().last().unwrap_or("").trim());
        }
        let report = dk(&["run", "--rm", "--network", "none", "--entrypoint", "cat", &derived, "/geo/mcp-derived.txt"])
            .unwrap_or_default();
        let (done, missing) = placed(&report);
        if done.is_empty() {
            let _ = dk(&["rmi", "-f", &derived]);
            anyhow::bail!(
                "the image has no copy of the MCP configuration ({}), so there is nothing to put the bridge in front of",
                missing.join(", ")
            );
        }
        self.state.images.insert(format!("{id}#base"), tag.to_string());
        self.state.images.insert(id.to_string(), derived);
        let mut s = format!("bridged ({runtime}; base {base}): configuration placed at {}", done.join(", "));
        if !missing.is_empty() {
            s.push_str(&format!("; no copy of {} in the image", missing.join(", ")));
        }
        Ok(s)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_derived_dockerfile_pins_the_base_and_restores_the_user() {
        let t = dockerfile_text("sha256:abc", "app", "RUN true");
        assert_eq!(t, "FROM sha256:abc\nUSER root\nRUN true\nUSER app\n");
        assert_eq!(dockerfile_text("x", "", "RUN true\n"), "FROM x\nUSER root\nRUN true\n");
    }

    #[test]
    fn the_placing_report_is_read() {
        let (p, m) = placed("placed /app/.mcp.json\nmissing agent.json\nnoise\nplaced /srv/a.json\n");
        assert_eq!(p, ["/app/.mcp.json", "/srv/a.json"]);
        assert_eq!(m, ["agent.json"]);
        assert_eq!(placed(""), (vec![], vec![]));
    }

    #[test]
    fn a_spec_is_read_from_the_file_the_inference_writes() {
        let d = std::env::temp_dir().join(format!("geo-derive-test-{}", std::process::id()));
        std::fs::create_dir_all(&d).unwrap();
        let f = d.join("agent.json");
        std::fs::write(&f, r#"{"service":"agent","python":"RUN a","node":"RUN b"}"#).unwrap();
        assert_eq!(DeriveSpec::load(&f), Some(DeriveSpec { python: "RUN a".into(), node: "RUN b".into() }));
        assert_eq!(DeriveSpec::load(&d.join("none.json")), None);
        let _ = std::fs::remove_dir_all(&d);
    }
}
