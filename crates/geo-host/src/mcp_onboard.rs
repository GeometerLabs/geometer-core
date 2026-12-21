//! Wrapping MCP servers for someone who has not read the docs (ADR-0053 slice M8): the plain-language preview
//! the CLI and the workspace both show, and the project page's "wrap your MCP servers" step.
//!
//! The wrapping itself is `geo_discover::mcp_wrap`; this module only describes it, finds the files of a project
//! and writes them after the person has confirmed.

use crate::mcp_state::{self, project_root};
use anyhow::{Context, Result, bail};
use geo_discover::mcp_wrap::{self, Change, Wrapper};
use serde_json::{Value as J, json};
use std::path::{Path, PathBuf};

/// What a wrapped server does until the person chooses otherwise.
pub const PASS_WORDS: &str = "through Geometer (pass: nothing changes until you choose try or guard)";

const LONGEST: usize = 90;

/// How an entry starts its server, in a few words: `npx -y @stripe/mcp`, or `http https://…`.
pub fn describe(before: &str) -> String {
    let v: J = serde_json::from_str(&mcp_wrap::clean_jsonc(before)).unwrap_or(J::Null);
    let text = if let Some(c) = v["command"].as_str() {
        let args = v["args"].as_array().into_iter().flatten().filter_map(|a| a.as_str());
        std::iter::once(c).chain(args).collect::<Vec<_>>().join(" ")
    } else if let Some(u) = ["url", "serverUrl", "httpUrl"].iter().find_map(|k| v[*k].as_str()) {
        format!("http {u}")
    } else {
        "its current command".to_string()
    };
    match text.char_indices().nth(LONGEST) {
        Some((i, _)) => format!("{}…", &text[..i]),
        None => text,
    }
}

/// One line per server: `stripe: npx -y @stripe/mcp → through Geometer (pass: …)`.
pub fn line(c: &Change) -> String {
    format!("{}: {} → {PASS_WORDS}", c.name, describe(&c.before))
}

/// One configuration file with the change that wrapping would make.
pub struct FilePlan {
    pub file: PathBuf,
    pub text: String,
    pub changes: Vec<Change>,
    /// Servers already wrapped.
    pub wrapped: usize,
}

/// This `geo` as an assistant's configuration should name it: an installed copy lives in
/// `<prefix>/lib/geometer/<version>/bin/geo`, and a configuration naming that folder would point at an old
/// version after an upgrade, so it names `<prefix>/lib/geometer/current/bin/geo` when that exists.
pub fn stable_exe(exe: &Path) -> PathBuf {
    let up = |p: &Path, n: usize| p.ancestors().nth(n).map(Path::to_path_buf);
    if let (Some(lib), Some(parent)) = (up(exe, 3), up(exe, 4))
        && lib.file_name().is_some_and(|n| n == "geometer")
        && parent.file_name().is_some_and(|n| n == "lib")
        && exe.file_name().is_some_and(|n| n == "geo")
        && let Some(bin) = exe.parent()
        && bin.file_name().is_some_and(|n| n == "bin")
    {
        let current = lib.join("current").join("bin").join("geo");
        if current.exists() {
            return current;
        }
    }
    exe.to_path_buf()
}

/// The `geo` that wrapped entries should start: `GEO_BIN`, this program when it is `geo`, the installer's
/// `current`, the installer's `bin`, then the PATH.
pub fn locate_geo() -> Option<PathBuf> {
    if let Some(p) = std::env::var_os("GEO_BIN") {
        return Some(PathBuf::from(p));
    }
    if let Ok(exe) = std::env::current_exe()
        && exe.file_name().is_some_and(|n| n == "geo")
    {
        return Some(stable_exe(&exe.canonicalize().unwrap_or(exe)));
    }
    let home = std::env::var_os("HOME").map(PathBuf::from).unwrap_or_default();
    let mut dirs = vec![home.join(".local/lib/geometer/current/bin"), home.join(".local/bin")];
    dirs.extend(std::env::split_paths(&std::env::var_os("PATH").unwrap_or_default()));
    dirs.into_iter().map(|d| d.join("geo")).find(|p| p.is_file()).map(|p| stable_exe(&p.canonicalize().unwrap_or(p)))
}

/// The MCP configuration files of a project and what wrapping each would change. Files that cannot be edited
/// as text are left out.
pub fn plan(root: &Path, geo: &Path, home: Option<&Path>) -> Result<Vec<FilePlan>> {
    let before: Vec<String> = home.map(|h| vec!["--home".into(), h.display().to_string()]).unwrap_or_default();
    let geo = geo.display().to_string();
    let project = project_root(root).display().to_string();
    let mut out = vec![];
    for f in geo_discover::snapshot_files(root)?.into_iter().filter(|f| mcp_wrap::config_name(f)) {
        let file = root.join(f);
        let Ok(text) = std::fs::read_to_string(&file) else { continue };
        let w = Wrapper { geo: &geo, before: &before, pack: None, project: Some(&project) };
        let Ok(r) = mcp_wrap::wrap_text(&text, &w, None) else { continue };
        let wrapped = mcp_wrap::entries(&text).map_or(0, |es| es.iter().filter(|e| e.wrapped()).count());
        if !r.changes.is_empty() || wrapped > 0 {
            out.push(FilePlan { file, text: r.text, changes: r.changes, wrapped });
        }
    }
    Ok(out)
}

fn rel(root: &Path, f: &Path) -> String {
    f.strip_prefix(root).unwrap_or(f).display().to_string()
}

/// What the project page shows: how many servers there are, how many are not wrapped yet, and the preview.
/// The preview is only for servers not yet wrapped, and `geo` says whether the step can be done now.
pub fn status(root: &Path, home: Option<&Path>) -> Result<J> {
    let geo = locate_geo();
    let plans = plan(root, geo.as_deref().unwrap_or(Path::new("geo")), home)?;
    let todo: usize = plans.iter().map(|p| p.changes.len()).sum();
    let wrapped: usize = plans.iter().map(|p| p.wrapped).sum();
    let files: Vec<J> = plans
        .iter()
        .filter(|p| !p.changes.is_empty())
        .map(|p| json!({"file": rel(root, &p.file), "servers": p.changes.iter().map(line).collect::<Vec<_>>()}))
        .collect();
    Ok(json!({
        "servers": todo + wrapped, "to_wrap": todo, "wrapped": wrapped, "files": files,
        "can_wrap": geo.is_some(),
        "try_command": "geo mcp try -- <how you run your agent>",
    }))
}

/// Wrap every server that is not wrapped yet, in the project's MCP files. Called only after the person pressed
/// the confirm button; nothing else calls it.
pub fn wrap_project(root: &Path, home: Option<&Path>) -> Result<J> {
    let Some(geo) = locate_geo() else {
        bail!(
            "Geometer's `geo` command is not installed, and wrapping needs it. Install it with: curl -fsSL https://geometer.dev/install.sh | sh"
        );
    };
    wrap_project_with(root, &geo, home)
}

pub fn wrap_project_with(root: &Path, geo: &Path, home: Option<&Path>) -> Result<J> {
    let plans = plan(root, geo, home)?;
    let mut written = vec![];
    for p in plans.iter().filter(|p| !p.changes.is_empty()) {
        mcp_state::write_atomic(&p.file, p.text.as_bytes()).with_context(|| p.file.display().to_string())?;
        written.push(rel(root, &p.file));
    }
    let n: usize = plans.iter().map(|p| p.changes.len()).sum();
    Ok(json!({"wrapped": n, "files": written, "try_command": "geo mcp try -- <how you run your agent>"}))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn an_installed_geo_is_named_by_its_current_link() {
        let d = tempfile::tempdir().unwrap();
        let lib = d.path().join("lib/geometer");
        for v in ["0.1.0", "current"] {
            std::fs::create_dir_all(lib.join(v).join("bin")).unwrap();
            std::fs::write(lib.join(v).join("bin/geo"), "").unwrap();
        }
        assert_eq!(stable_exe(&lib.join("0.1.0/bin/geo")), lib.join("current/bin/geo"));
        let dev = d.path().join("target/debug/geo");
        assert_eq!(stable_exe(&dev), dev);
    }

    #[test]
    fn describes_a_command_and_an_address() {
        assert_eq!(describe(r#"{ "command": "npx", "args": ["-y", "@stripe/mcp"] }"#), "npx -y @stripe/mcp");
        assert_eq!(describe(r#"{ "url": "https://mcp.example.com/sse" }"#), "http https://mcp.example.com/sse");
        assert_eq!(describe("{ // note\n \"command\": \"node\", }"), "node");
        assert_eq!(describe("nonsense"), "its current command");
        assert!(describe(&format!("{{\"command\": \"{}\"}}", "x".repeat(300))).ends_with('…'));
    }

    #[test]
    fn plan_status_and_write() {
        let d = tempfile::tempdir().unwrap();
        std::fs::write(
            d.path().join(".mcp.json"),
            r#"{"mcpServers": {"stripe": {"command": "npx", "args": ["-y", "@stripe/mcp"]}}}"#,
        )
        .unwrap();
        let fake = d.path().join("geo");
        std::fs::write(&fake, "").unwrap();
        let p = plan(d.path(), &fake, None).unwrap();
        assert_eq!(p.len(), 1);
        assert_eq!(line(&p[0].changes[0]), format!("stripe: npx -y @stripe/mcp → {PASS_WORDS}"));
        let s = status(d.path(), None).unwrap();
        assert_eq!((s["servers"].as_u64(), s["to_wrap"].as_u64()), (Some(1), Some(1)));
        // Nothing is written until the person confirms.
        assert!(!std::fs::read_to_string(d.path().join(".mcp.json")).unwrap().contains("proxy"));
        let w = wrap_project_with(d.path(), &fake, None).unwrap();
        assert_eq!(w["wrapped"], 1);
        assert!(std::fs::read_to_string(d.path().join(".mcp.json")).unwrap().contains("proxy"));
        let s = status(d.path(), None).unwrap();
        assert_eq!((s["to_wrap"].as_u64(), s["wrapped"].as_u64()), (Some(0), Some(1)));
    }
}
