//! Geometer local host: the application services behind the `geo` CLI
//! (architecture §3). One modular library, not a set of services: discovery
//! orchestration, sandbox sessions, execution, result import and durable
//! records. [`app`] is the application-service layer the CLI, `geo ci`,
//! `geo mcp` share.

pub mod adapter_run;
pub mod app;
pub mod appdb;
pub mod assessment;
pub mod bundle;
pub mod certificate;
pub mod certlink;
pub mod checklist;
pub mod ci_snippet;
pub mod conditions;
pub mod current_model;
pub mod decisions;
pub mod decl;
pub mod depcache;
pub mod docker;
pub mod docker_setup;
pub mod doctor;
pub mod domain;
pub mod envs;
pub mod explore;
pub mod facts;
pub mod guard;
pub mod guard_state;
pub mod home;
pub mod infer;
pub mod live;
pub mod local_model;
pub mod mcp_onboard;
pub mod mcp_record;
pub mod mcp_state;
pub mod mcp_try;
pub mod mcp_world;
pub mod model_setting;
pub mod netledger;
pub mod procs;
pub mod promote;
pub mod prove;
pub mod replay;
pub mod results;
pub mod retention;
pub mod rules;
pub mod run;
pub mod sandbox;
pub mod session;
pub mod situations;
pub mod stability;
pub mod stdio;
pub mod suggest;
pub mod trust;
pub mod upgrade;
pub mod workload;

pub use geo_models as models;
pub use home::Home;

/// Convert any [`geo_contracts::Canon`] value into a [`serde_json::Value`] via its
/// canonical JSON representation.
pub(crate) fn canonical_json<T: geo_contracts::Canon>(v: &T) -> serde_json::Value {
    serde_json::from_slice(&v.encode()).unwrap_or(serde_json::Value::Null)
}

/// Atomically write `bytes` to `path` via a unique sibling temp file (PID + atomic counter)
/// in the same directory, cleaning up the temp file on failure.
pub(crate) fn write_atomic(path: &std::path::Path, bytes: &[u8]) -> anyhow::Result<()> {
    use anyhow::Context as _;
    use std::sync::atomic::{AtomicU64, Ordering};

    static COUNTER: AtomicU64 = AtomicU64::new(0);

    if let Some(d) = path.parent()
        && !d.as_os_str().is_empty()
    {
        std::fs::create_dir_all(d).with_context(|| format!("creating {}", d.display()))?;
    }
    let seq = COUNTER.fetch_add(1, Ordering::Relaxed);
    let pid = std::process::id();
    let file_name = path.file_name().and_then(|n| n.to_str()).unwrap_or("file");
    let tmp = path.with_file_name(format!(".{file_name}.geo-tmp.{pid}.{seq}"));
    if let Err(e) = std::fs::write(&tmp, bytes) {
        let _ = std::fs::remove_file(&tmp);
        return Err(e).with_context(|| format!("writing {}", tmp.display()));
    }
    if let Err(e) = std::fs::rename(&tmp, path) {
        let _ = std::fs::remove_file(&tmp);
        return Err(e).with_context(|| format!("renaming {} to {}", tmp.display(), path.display()));
    }
    Ok(())
}
