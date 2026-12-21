//! A small ledger of the network activity Geometer itself starts, for the "Under the hood" view (ADR-0048,
//! decision 3). It is a capped JSON-lines file in the host home, not memory, because checks run in detached worker
//! processes and the workspace server must see what they did.
//!
//! What it records is deliberately narrow and labelled by who made the call: model API calls the host makes,
//! the download of the local model runner and model, and (read from other records at view time, see
//! `crate::activity`) Docker image pulls and where each Guard forwards. It never records a request or response body,
//! a path, a query, credentials or environment: only the destination's host, why, who, and a byte count when known.
//! It is best effort: a failure to write is ignored and never stops the work that was being recorded.

use serde::{Deserialize, Serialize};
use std::io::Write;
use std::path::{Path, PathBuf};
use std::sync::Mutex;

const FILE: &str = "network-ledger.jsonl";
/// The file is trimmed to its newest [`KEEP`] lines when it grows past [`MAX_BYTES`].
const MAX_BYTES: u64 = 192 * 1024;
const KEEP: usize = 400;

pub const KINDS: [&str; 5] = ["model_api", "model_download", "image_pull", "guard_upstream", "other"];
pub const WHO: [&str; 3] = ["geometer", "docker_daemon", "agent_container"];

#[derive(Serialize, Deserialize, Clone, Debug, PartialEq)]
pub struct Entry {
    pub at_ms: u64,
    pub kind: String,
    pub destination: String,
    pub purpose: String,
    pub by: String,
    pub bytes: Option<u64>,
}

static DIR: Mutex<Option<PathBuf>> = Mutex::new(None);

/// Where this process writes: the home it opened (called by `Home::open`).
pub fn set_dir(dir: &Path) {
    if let Ok(mut d) = DIR.lock() {
        *d = Some(dir.to_path_buf());
    }
}

fn dir() -> PathBuf {
    DIR.lock().ok().and_then(|d| d.clone()).unwrap_or_else(crate::home::Home::default_dir)
}

/// The host (and port) of an address, without scheme, credentials, path or query.
pub fn host_only(addr: &str) -> String {
    let a = addr.trim();
    let a = a.split_once("://").map_or(a, |x| x.1);
    let a = a.split(['/', '?', '#']).next().unwrap_or("");
    let a = a.rsplit_once('@').map_or(a, |x| x.1);
    a.chars().take(120).collect()
}

fn now_ms() -> u64 {
    std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map_or(0, |d| d.as_millis() as u64)
}

/// Note one network use by Geometer (best effort). `kind` is one of [`KINDS`], `by` one of [`WHO`]; anything else
/// is stored as `other` / `geometer`.
pub fn record(kind: &str, destination: &str, purpose: &str, by: &str, bytes: Option<u64>) {
    let _ = record_in(&dir(), kind, destination, purpose, by, bytes);
}

pub fn record_in(
    dir: &Path,
    kind: &str,
    destination: &str,
    purpose: &str,
    by: &str,
    bytes: Option<u64>,
) -> std::io::Result<()> {
    let e = Entry {
        at_ms: now_ms(),
        kind: if KINDS.contains(&kind) { kind } else { "other" }.to_string(),
        destination: host_only(destination),
        purpose: purpose.chars().take(200).collect(),
        by: if WHO.contains(&by) { by } else { "geometer" }.to_string(),
        bytes,
    };
    std::fs::create_dir_all(dir)?;
    let p = dir.join(FILE);
    let mut line = serde_json::to_vec(&e).map_err(std::io::Error::other)?;
    line.push(b'\n');
    // One O_APPEND write of one line: processes appending at once do not interleave within a line.
    std::fs::OpenOptions::new().create(true).append(true).open(&p)?.write_all(&line)?;
    if std::fs::metadata(&p).is_ok_and(|m| m.len() > MAX_BYTES) {
        let all = recent_in(dir, usize::MAX);
        let keep: Vec<&Entry> = all.iter().take(KEEP).rev().collect();
        let mut out = vec![];
        for e in keep {
            out.extend(serde_json::to_vec(e).unwrap_or_default());
            out.push(b'\n');
        }
        let tmp = dir.join(format!("{FILE}.tmp"));
        std::fs::write(&tmp, out)?;
        std::fs::rename(tmp, p)?;
    }
    Ok(())
}

/// The newest entries first, at most `limit`.
pub fn recent_in(dir: &Path, limit: usize) -> Vec<Entry> {
    let text = std::fs::read_to_string(dir.join(FILE)).unwrap_or_default();
    let mut v: Vec<Entry> = text.lines().filter_map(|l| serde_json::from_str(l).ok()).collect();
    v.reverse();
    v.truncate(limit);
    v
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_the_host_is_kept() {
        assert_eq!(host_only("https://user:secret@api.example.com:8443/v1/chat?key=abc#x"), "api.example.com:8443");
        assert_eq!(host_only("127.0.0.1:11434"), "127.0.0.1:11434");
        assert_eq!(host_only("http://localhost/api/pull"), "localhost");
    }

    #[test]
    fn entries_are_labelled_capped_and_newest_first() {
        let d = tempfile::tempdir().unwrap();
        record_in(d.path(), "model_api", "https://api.example.com/v1?key=abc", "suggest rules", "geometer", None)
            .unwrap();
        record_in(d.path(), "nonsense", "x", "y", "someone", Some(5)).unwrap();
        let r = recent_in(d.path(), 10);
        assert_eq!(r.len(), 2);
        assert_eq!((r[0].kind.as_str(), r[0].by.as_str(), r[0].bytes), ("other", "geometer", Some(5)));
        assert_eq!(r[1].destination, "api.example.com");
        let text = std::fs::read_to_string(d.path().join(FILE)).unwrap();
        assert!(!text.contains("abc"), "no query or key is kept: {text}");
        for i in 0..4000 {
            record_in(
                d.path(),
                "other",
                "host.example",
                &format!("a reasonably long purpose text number {i} to grow the file"),
                "geometer",
                None,
            )
            .unwrap();
        }
        assert!(std::fs::metadata(d.path().join(FILE)).unwrap().len() <= MAX_BYTES + 512);
        assert!(recent_in(d.path(), usize::MAX).len() < 4000, "the ledger was trimmed");
    }
}
