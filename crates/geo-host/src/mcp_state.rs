//! What `geo mcp proxy` keeps in the Geometer home, as plain files (ADR-0053): the mode of each server, and the tool
//! catalogue. The proxy is started by an MCP client, once per server, so nothing here opens the home's store.
//!
//! - `<home>/mcp/modes.json`: `{"projects": {"<project folder>": {"<server>" or "*": {"mode", "expires_ms", "guard_config"}}}}`.
//! - `<home>/mcp/catalogue/<project>/<server>.json`: the tools a server listed (names, input schemas, annotations)
//!   and how each is classified. Never a call's arguments or results.

use anyhow::{Context, Result};
use geo_infer::mcp_class;
use serde_json::{Value as J, json};
use sha2::{Digest, Sha256};
use std::path::{Path, PathBuf};

/// Write a file atomically via a unique sibling temp file and rename.
pub fn write_atomic(path: &Path, bytes: &[u8]) -> Result<()> {
    crate::write_atomic(path, bytes)
}

pub fn now_ms() -> u64 {
    std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map_or(0, |d| d.as_millis() as u64)
}

/// The project folder a directory belongs to: the nearest folder at or above it that looks like one.
pub fn project_root(start: &Path) -> PathBuf {
    let start = start.canonicalize().unwrap_or_else(|_| start.to_path_buf());
    start
        .ancestors()
        .find(|d| {
            [".git", ".mcp.json", ".geometer", "package.json", "pyproject.toml", "Cargo.toml"]
                .iter()
                .any(|m| d.join(m).exists())
        })
        .unwrap_or(&start)
        .to_path_buf()
}

// ------------------------------------------------------------------------------------------------- modes

pub fn modes_path(home: &Path) -> PathBuf {
    home.join("mcp").join("modes.json")
}

/// The mode a proxy runs in.
#[derive(Clone, Debug, PartialEq)]
pub struct Active {
    /// `pass`, `guard`, `try`, `record`, or `refuse` (the modes file cannot be read).
    pub mode: String,
    /// Why it is not what was set (an ended try), or what is wrong.
    pub note: String,
    pub guard_config: Option<PathBuf>,
    /// Try mode: the address of the project's pack world (loopback), and the pack it serves.
    pub world: Option<String>,
    /// Record mode: when it ends (ms since the epoch).
    pub expires_ms: Option<u64>,
}

/// Set a mode for a server of a project (`"*"`: every server of it).
pub fn set_mode(
    home: &Path,
    project: &Path,
    server: &str,
    mode: &str,
    guard_config: Option<&Path>,
    for_ms: Option<u64>,
) -> Result<()> {
    let path = modes_path(home);
    let mut v: J = match std::fs::read_to_string(&path) {
        Ok(t) => serde_json::from_str(&t)
            .with_context(|| format!("{} is not valid JSON; fix or remove it", path.display()))?,
        Err(_) => json!({}),
    };
    let mut e = json!({"mode": mode, "set_ms": now_ms()});
    if let Some(ms) = for_ms {
        e["expires_ms"] = json!(now_ms() + ms);
    }
    if let Some(g) = guard_config {
        e["guard_config"] = json!(g.display().to_string());
    }
    let key = project.display().to_string();
    if server == "*" {
        // Every server: the project's own choices for single servers go.
        v["projects"][&key] = json!({});
    }
    v["projects"][&key][server] = e;
    write_atomic(&path, (serde_json::to_string_pretty(&v)? + "\n").as_bytes())
}

/// The mode for `server`, looked up for the folder the proxy runs in and the folders above it. Try and record end on
/// their own (back to pass); guard never does. No file, or no entry: pass.
pub fn active_mode(home: &Path, cwd: &Path, server: &str, now: u64) -> Active {
    let path = modes_path(home);
    let pass = |note: &str| Active {
        mode: "pass".into(),
        note: note.into(),
        guard_config: None,
        world: None,
        expires_ms: None,
    };
    let Ok(text) = std::fs::read_to_string(&path) else { return pass("") };
    let Ok(v) = serde_json::from_str::<J>(&text) else {
        return Active {
            mode: "refuse".into(),
            note: format!("{} cannot be read", path.display()),
            guard_config: None,
            world: None,
            expires_ms: None,
        };
    };
    let cwd = cwd.canonicalize().unwrap_or_else(|_| cwd.to_path_buf());
    for dir in cwd.ancestors() {
        let Some(p) = v["projects"].get(dir.display().to_string()) else { continue };
        let Some(e) = p.get(server).or_else(|| p.get("*")) else { continue };
        let mode = e["mode"].as_str().unwrap_or("pass");
        if matches!(mode, "try" | "record") && e["expires_ms"].as_u64().is_some_and(|x| x <= now) {
            return pass(&format!("{mode} ended"));
        }
        let g = e["guard_config"].as_str().map(PathBuf::from);
        let world = (mode == "try").then(|| e["world"].as_str().map(String::from)).flatten();
        return Active {
            mode: mode.into(),
            note: String::new(),
            guard_config: g,
            world,
            expires_ms: e["expires_ms"].as_u64(),
        };
    }
    pass("")
}

/// What a project's entries in the modes file were, to put back when a try ends.
pub type Saved = Option<J>;

fn read_modes(home: &Path) -> Result<J> {
    let path = modes_path(home);
    match std::fs::read_to_string(&path) {
        Ok(t) => {
            serde_json::from_str(&t).with_context(|| format!("{} is not valid JSON; fix or remove it", path.display()))
        }
        Err(_) => Ok(json!({})),
    }
}

/// Start a try for a project: its `*` entry becomes `try` with the world's address and an end time, and every other
/// entry of the project (a server in guard mode) stays as it is,
/// and a server named in pass mode is put in try. Returns what the project's entries were, for [`end_try`].
pub fn begin_try(home: &Path, project: &Path, world: &str, pack: &str, for_ms: u64) -> Result<Saved> {
    let mut v = read_modes(home)?;
    let key = project.display().to_string();
    let saved = v["projects"].get(&key).cloned();
    anyhow::ensure!(
        v["projects"][&key]["*"]["mode"] != "guard",
        "every server of this project is in guard mode, and a try would replace that. Run `geo mcp mode <server> pass` for the servers to try, then try again."
    );
    let e = json!({"mode": "try", "set_ms": now_ms(), "expires_ms": now_ms() + for_ms, "world": world, "pack": pack});
    // A server the person set to pass by name would otherwise beat `*`; a guarded one stays guarded.
    if let Some(m) = v["projects"][&key].as_object_mut() {
        for entry in m.values_mut().filter(|x| x["mode"] != "guard") {
            *entry = e.clone();
        }
    }
    v["projects"][&key]["*"] = e;
    write_atomic(&modes_path(home), (serde_json::to_string_pretty(&v)? + "\n").as_bytes())?;
    Ok(saved)
}

/// End a try: the project's entries go back to what they were before it began.
pub fn end_try(home: &Path, project: &Path, saved: Saved) -> Result<()> {
    let mut v = read_modes(home)?;
    let key = project.display().to_string();
    match saved {
        Some(s) => v["projects"][&key] = s,
        None => {
            if let Some(p) = v["projects"].as_object_mut() {
                p.remove(&key);
            }
        }
    }
    write_atomic(&modes_path(home), (serde_json::to_string_pretty(&v)? + "\n").as_bytes())
}

// --------------------------------------------------------------------------------------------- catalogue

fn project_dir(home: &Path, project: &Path) -> PathBuf {
    let h = hex::encode(Sha256::digest(project.display().to_string().as_bytes()));
    home.join("mcp").join("catalogue").join(&h[..16])
}

/// Keep what a `tools/list` answer holds: for each tool its name, input schema, annotations and class.
/// `tools` is the answer's `result.tools`. Descriptions and every call's arguments and results are left out.
pub fn save_catalogue(home: &Path, project: &Path, server: &str, tools: &[J], merge: bool) -> Result<()> {
    let file: String =
        server.chars().map(|c| if c.is_ascii_alphanumeric() || "-_.".contains(c) { c } else { '_' }).collect();
    let path = project_dir(home, project).join(format!("{file}.json"));
    let mut kept: Vec<J> = if merge {
        std::fs::read_to_string(&path)
            .ok()
            .and_then(|t| serde_json::from_str::<J>(&t).ok())
            .and_then(|v| v["tools"].as_array().cloned())
            .unwrap_or_default()
    } else {
        vec![]
    };
    for t in tools {
        let Some(name) = t["name"].as_str() else { continue };
        let tool = mcp_class::tool_of(name, t.get("annotations"), t.get("inputSchema"));
        let (class, why) = mcp_class::classify(&tool);
        let e = json!({"name": name, "inputSchema": t.get("inputSchema"), "annotations": t.get("annotations"),
            "class": class.as_str(), "why": why});
        kept.retain(|k| k["name"] != name);
        kept.push(e);
    }
    let v = json!({"server": server, "project": project.display().to_string(), "updated_ms": now_ms(), "tools": kept});
    write_atomic(&path, (serde_json::to_string_pretty(&v)? + "\n").as_bytes())
}

/// The catalogues kept for a project, by server name.
pub fn load_catalogues(home: &Path, project: &Path) -> Vec<J> {
    let mut out: Vec<J> = std::fs::read_dir(project_dir(home, project))
        .into_iter()
        .flatten()
        .flatten()
        .filter_map(|e| std::fs::read_to_string(e.path()).ok())
        .filter_map(|t| serde_json::from_str(&t).ok())
        .collect();
    out.sort_by_key(|c: &J| c["server"].as_str().unwrap_or("").to_string());
    out
}

/// A catalogue's tools as the inference reads a listing. A tool's class decides what it is told: a changing tool is
/// listed as one that changes something, a reading tool as read only, and an unknown tool with no hint, so the
/// tool's own annotations never decide alone.
pub fn listing_of(catalogue: &J) -> Vec<geo_infer::openapi::McpTool> {
    catalogue["tools"]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(|t| {
            let (ro, d) = match t["class"].as_str() {
                Some("reading") => (Some(true), Some(false)),
                Some("changing") => (Some(false), None),
                _ => (None, None),
            };
            Some(geo_infer::openapi::McpTool {
                name: t["name"].as_str()?.to_string(),
                read_only: ro,
                destructive: d,
                idempotent: None,
                input_schema: t.get("inputSchema").filter(|s| !s.is_null()).cloned(),
                description: None,
            })
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn modes_are_per_project_and_server_and_try_ends_but_guard_does_not() {
        let d = tempfile::tempdir().unwrap();
        let proj = d.path().join("proj");
        std::fs::create_dir_all(proj.join("sub")).unwrap();
        let proj = proj.canonicalize().unwrap();
        let h = d.path().join("home");
        assert_eq!(active_mode(&h, &proj, "s", 0).mode, "pass");
        set_mode(&h, &proj, "*", "guard", Some(Path::new("/g/guard.toml")), None).unwrap();
        set_mode(&h, &proj, "a", "pass", None, None).unwrap();
        let sub = proj.join("sub");
        assert_eq!(
            active_mode(&h, &sub, "s", 0),
            Active {
                mode: "guard".into(),
                note: String::new(),
                guard_config: Some("/g/guard.toml".into()),
                world: None,
                expires_ms: None
            }
        );
        assert_eq!(active_mode(&h, &sub, "a", 0).mode, "pass", "a named server beats *");
        assert_eq!(active_mode(&h, d.path(), "s", 0).mode, "pass", "another folder");
        set_mode(&h, &proj, "t", "try", None, Some(1_000)).unwrap();
        let soon = now_ms() + 500;
        assert_eq!(active_mode(&h, &proj, "t", soon).mode, "try");
        let later = active_mode(&h, &proj, "t", now_ms() + 5_000);
        assert_eq!((later.mode.as_str(), later.note.as_str()), ("pass", "try ended"));
        set_mode(&h, &proj, "g2", "guard", None, Some(1)).unwrap();
        assert_eq!(active_mode(&h, &proj, "g2", now_ms() + 99_999).mode, "guard", "guard has no end");
        std::fs::write(modes_path(&h), "{broken").unwrap();
        assert_eq!(active_mode(&h, &proj, "s", 0).mode, "refuse");
    }

    #[test]
    fn a_catalogue_keeps_tools_and_never_values_and_listing_follows_the_class() {
        let d = tempfile::tempdir().unwrap();
        let tools = vec![
            json!({"name": "get_order", "description": "Fetch an order.", "inputSchema": {"properties": {"order_id": {}}}, "annotations": {"readOnlyHint": true}}),
            json!({"name": "delete_file", "inputSchema": {"properties": {"path": {}}}, "annotations": {"readOnlyHint": true}}),
        ];
        save_catalogue(d.path(), Path::new("/p"), "fs", &tools, false).unwrap();
        save_catalogue(d.path(), Path::new("/p"), "fs", &[json!({"name": "send_email"})], true).unwrap();
        let c = load_catalogues(d.path(), Path::new("/p"));
        assert_eq!(c.len(), 1);
        let classes: Vec<(&str, &str)> = c[0]["tools"]
            .as_array()
            .unwrap()
            .iter()
            .map(|t| (t["name"].as_str().unwrap(), t["class"].as_str().unwrap()))
            .collect();
        assert_eq!(classes, [("get_order", "reading"), ("delete_file", "unknown"), ("send_email", "changing")]);
        assert!(!c[0].to_string().contains("Fetch an order"), "descriptions are not kept");
        let l = listing_of(&c[0]);
        assert_eq!((l[0].read_only, l[1].read_only, l[2].read_only), (Some(true), None, Some(false)));
        assert!(load_catalogues(d.path(), Path::new("/other")).is_empty());
    }

    /// A server the sandbox never started (a package that needs the network) still gets its tools into the project's
    /// inferred contracts, from the catalogue, and a changing tool with an intent key becomes an effect with one.
    #[test]
    fn a_catalogue_feeds_the_inferred_contracts_by_class_not_by_hint() {
        use geo_infer::{Answers, Declared, Observed, Project, Svc, infer};
        let d = tempfile::tempdir().unwrap();
        std::fs::write(
            d.path().join("agent.Dockerfile"),
            "FROM node:22\nWORKDIR /ws\nCOPY . .\nCOPY <<\"EOF\" /agent/agent.json\n{\"endpointUrl\": \"http://model.example/v1\",\n \"servers\": [{\"type\": \"http\", \"url\": \"http://tools.example/mcp\"},\n  {\"type\": \"stdio\", \"command\": \"npx\", \"args\": [\"-y\", \"@acme/orders-mcp\"]}]}\nEOF\nCOPY <<\"EOF\" /agent/drive.mjs\nconst task = 1;\nEOF\n",
        )
        .unwrap();
        std::fs::create_dir_all(d.path().join("src")).unwrap();
        std::fs::write(d.path().join("src/index.ts"), "import OpenAI from 'openai';\n").unwrap();
        let p = Project {
            root: d.path().to_path_buf(),
            has_compose: true,
            services: vec![Svc {
                id: "reviewer".into(),
                application: true,
                context: Some(".".into()),
                dockerfile: Some("agent.Dockerfile".into()),
                env: [("OPENAI_API_ENDPOINT".to_string(), "http://model.example/v1".to_string())].into(),
                ..Default::default()
            }],
            ..Default::default()
        };
        let stat = infer(&p, &Declared::default(), &Answers::new(), &[], false);
        let npx = stat.mcp_servers.iter().find(|s| s.command.as_deref() == Some("npx")).unwrap();
        assert_eq!(npx.verdict, "refused", "the sandbox does not start it");
        let home = tempfile::tempdir().unwrap();
        let tools = vec![
            json!({"name": "get_order", "inputSchema": {"properties": {"order_id": {"type": "string"}}, "required": ["order_id"]}, "annotations": {"readOnlyHint": true}}),
            json!({"name": "refund", "inputSchema": {"properties": {"order_id": {"type": "string"}, "amount": {"type": "number"}}, "required": ["order_id", "amount"]}}),
            json!({"name": "delete_file", "inputSchema": {"properties": {"path": {"type": "string"}}, "required": ["path"]}, "annotations": {"readOnlyHint": true}}),
        ];
        save_catalogue(home.path(), d.path(), &npx.name, &tools, false).unwrap();
        let observed: Vec<Observed> = load_catalogues(home.path(), d.path())
            .iter()
            .map(|c| Observed {
                mcp_server: c["server"].as_str().map(String::from),
                mcp_listed: listing_of(c),
                ..Default::default()
            })
            .collect();
        let out = infer(&p, &Declared::default(), &Answers::new(), &observed, true);
        let effect = |t: &str| {
            out.facts
                .iter()
                .find(|f| f.subject == format!("tools.{t}") && f.kind == "effect_class")
                .map(|f| f.detail.clone())
        };
        assert!(effect("get_order").unwrap().starts_with("read"), "{:?}", effect("get_order"));
        assert!(effect("refund").unwrap().starts_with("effect"), "{:?}", effect("refund"));
        assert!(
            effect("delete_file").unwrap().starts_with("effect"),
            "a hint alone does not make it a read: {:?}",
            effect("delete_file")
        );
        let refund = out.tools_toml.split("mcp = \"refund\"").nth(1).expect("refund is a tool operation");
        assert!(refund.contains("intent_key = [\"order_id\", \"amount\"]"), "{refund}");
    }
}
