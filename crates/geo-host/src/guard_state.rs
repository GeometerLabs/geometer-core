//! A read-only look at the Guards set up for a project, for the trust summary and the launch conditions.
//!
//! `crate::guard` owns configuring and driving Guard; this module only reads what it wrote
//! (`<home>/guard/<project>/<tool>/guard.toml`, `bundle.json`) and asks a running Guard's admin port for its
//! status and recent decisions. Nothing here starts, stops or changes a Guard, and no credential is returned.

use crate::home::Home;
use geo_contracts::{Canon, PolicyBundle};
use serde_json::Value as J;
use std::io::{Read, Write};
use std::path::PathBuf;
use std::time::Duration;

/// One tool's Guard as the files and the admin port show it.
#[derive(Clone, Debug)]
pub struct ToolGuard {
    pub tool: String,
    pub dir: PathBuf,
    /// `shadow` or `enforce`, as configured.
    pub configured_mode: String,
    pub upstream: String,
    pub admin: String,
    /// The admin port answered a status request just now.
    pub running: bool,
    /// What the running Guard says its mode is (`enforce` or anything else for watching).
    pub runtime_mode: Option<String>,
    /// Operations its policy bundle routes.
    pub operations: Vec<String>,
    /// When it was started (the pid file's time), if known.
    pub started_ms: Option<u64>,
}

impl ToolGuard {
    /// `none` when it is not running (nothing is watched or stopped), else `watching` or `enforcing`.
    pub fn mode(&self) -> &'static str {
        if !self.running {
            return "none";
        }
        let m = self.runtime_mode.as_deref().unwrap_or(&self.configured_mode);
        if m == "enforce" { "enforcing" } else { "watching" }
    }

    pub fn routes(&self, operation: &str) -> bool {
        self.operations.iter().any(|o| o == operation)
    }

    pub fn words(&self, tool: &str) -> String {
        match (self.running, self.mode()) {
            (false, _) => format!(
                "Guard for {tool} is set up but not running, so nothing is watched or stopped. Start it to begin watching."
            ),
            (true, "enforcing") => {
                format!("Guard for {tool} is stopping calls that break its rules before they are sent.")
            }
            _ => {
                format!("Guard for {tool} is watching: it lets every call through and records what it would have done.")
            }
        }
    }
}

fn config_value(text: &str, key: &str) -> Option<String> {
    text.lines().find_map(|l| {
        let (k, v) = l.split_once('=')?;
        (k.trim() == key).then(|| v.trim().trim_matches('"').to_string())
    })
}

fn read_token(p: &std::path::Path) -> Option<String> {
    std::fs::read_to_string(p).ok().map(|s| s.trim().to_string()).filter(|s| !s.is_empty())
}

/// One GET to a Guard's admin port (short timeouts). `None` when it cannot be reached or does not answer 200.
pub fn admin_get(g: &ToolGuard, path: &str) -> Option<J> {
    use std::net::{TcpStream, ToSocketAddrs};
    let token = read_token(&g.dir.join("admin.token"))?;
    let addr = g.admin.to_socket_addrs().ok()?.next()?;
    let mut s = TcpStream::connect_timeout(&addr, Duration::from_millis(400)).ok()?;
    s.set_read_timeout(Some(Duration::from_secs(3))).ok()?;
    // One write, so a server that reads the request in a single call sees all of it.
    let req = format!(
        "GET {path} HTTP/1.1\r\nHost: {}\r\nAuthorization: Bearer {token}\r\nConnection: close\r\n\r\n",
        g.admin
    );
    s.write_all(req.as_bytes()).ok()?;
    let mut buf = vec![];
    s.read_to_end(&mut buf).ok();
    let text = String::from_utf8_lossy(&buf).to_string();
    let (head, rest) = text.split_once("\r\n\r\n")?;
    let status: u16 = head.split_whitespace().nth(1)?.parse().ok()?;
    if status != 200 {
        return None;
    }
    serde_json::from_str(rest).ok()
}

/// The Guards configured for a project, one per tool, sorted by tool name.
pub fn tool_guards(home: &Home, project: &str) -> Vec<ToolGuard> {
    let root = crate::guard::root_dir(home, project);
    let Ok(rd) = std::fs::read_dir(&root) else { return vec![] };
    let mut out = vec![];
    for e in rd.flatten() {
        let dir = e.path();
        let Ok(text) = std::fs::read_to_string(dir.join("guard.toml")) else { continue };
        let tool = e.file_name().to_string_lossy().into_owned();
        let operations = std::fs::read(dir.join("bundle.json"))
            .ok()
            .and_then(|b| PolicyBundle::decode(&b).ok())
            .map(|b| {
                let mut v: Vec<String> = b.routes.iter().map(|r| r.operation.clone()).collect();
                v.sort();
                v.dedup();
                v
            })
            .unwrap_or_default();
        let started_ms = std::fs::metadata(dir.join("guard.pid"))
            .and_then(|m| m.modified())
            .ok()
            .and_then(|t| t.duration_since(std::time::UNIX_EPOCH).ok())
            .map(|d| d.as_millis() as u64);
        let mut g = ToolGuard {
            tool,
            dir,
            configured_mode: config_value(&text, "mode").unwrap_or_default(),
            upstream: config_value(&text, "upstream").unwrap_or_default(),
            admin: config_value(&text, "admin_listen").unwrap_or_default(),
            running: false,
            runtime_mode: None,
            operations,
            started_ms,
        };
        if let Some(st) = admin_get(&g, "/admin/status") {
            g.running = true;
            g.runtime_mode = st["runtime"]["mode"].as_str().map(String::from);
        }
        out.push(g);
    }
    out.sort_by(|a, b| a.tool.cmp(&b.tool));
    out
}

/// One decision Guard recorded, reduced to what the conditions need.
#[derive(Clone, Debug, PartialEq)]
pub struct Seen {
    pub at_ms: u64,
    pub operation: String,
    /// `allow`, `deny` or `hold`.
    pub outcome: String,
    /// Guard actually stopped or held the call (false while it only watches).
    pub enforced: bool,
}

impl Seen {
    pub fn would_have_blocked(&self) -> bool {
        !self.enforced && (self.outcome == "deny" || self.outcome == "hold")
    }
}

fn ms(v: &J) -> Option<u64> {
    v.as_u64().or_else(|| v.as_str().and_then(|s| s.parse().ok()))
}

/// Parse an admin `/admin/decisions` answer (times may be numbers or strings).
pub fn parse_decisions(v: &J) -> Vec<Seen> {
    v["decisions"]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(|d| {
            Some(Seen {
                at_ms: ms(&d["at_ms"])?,
                operation: d["operation"].as_str().unwrap_or("").to_string(),
                outcome: d["outcome"].as_str().unwrap_or("").to_string(),
                enforced: d["enforced"].as_bool().unwrap_or(false),
            })
        })
        .collect()
}

/// Up to `limit` of a running Guard's most recent decisions; `None` when its history cannot be read.
pub fn recent_decisions(g: &ToolGuard, limit: u32) -> Option<Vec<Seen>> {
    admin_get(g, &format!("/admin/decisions?limit={limit}")).map(|v| parse_decisions(&v))
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn decisions_parse_with_string_or_number_times() {
        let v = json!({"decisions": [
            {"at_ms": "1790000000000", "operation": "refund", "outcome": "hold", "enforced": false},
            {"at_ms": 1790000001000u64, "operation": "refund", "outcome": "allow", "enforced": false},
            {"at_ms": "soon", "operation": "refund", "outcome": "allow"}]});
        let s = parse_decisions(&v);
        assert_eq!(s.len(), 2);
        assert!(s[0].would_have_blocked() && !s[1].would_have_blocked());
        assert_eq!(s[1].at_ms, 1_790_000_001_000);
    }

    #[test]
    fn a_guard_that_is_not_running_is_mode_none() {
        let g = ToolGuard {
            tool: "payments".into(),
            dir: PathBuf::new(),
            configured_mode: "shadow".into(),
            upstream: String::new(),
            admin: String::new(),
            running: false,
            runtime_mode: None,
            operations: vec!["refund".into()],
            started_ms: None,
        };
        assert_eq!(g.mode(), "none");
        assert!(g.words("payments").contains("not running"));
        assert!(g.routes("refund") && !g.routes("lookup"));
    }
}
