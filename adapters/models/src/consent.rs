//! Consent for models that run outside this machine (R18, ADR-0030).
//!
//! A hosted model is refused unless the customer agreed, for that *scope* and that
//! provider host. Scopes are recorded separately: agreeing to rule proposals does not
//! agree to a model-change check (which sends an agent's requests, not only code
//! excerpts). Consent is stored in the Geometer home, or given for one process with the
//! `--allow-hosted-model` flag or, for CI, `GEO_MODEL_CONSENT=proposals,check`.

use serde::{Deserialize, Serialize};
use std::path::{Path, PathBuf};

/// What the model is used for.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Scope {
    /// Suggesting candidate rules from repository excerpts (`geo rules propose --model`).
    #[default]
    Proposals,
    /// "Check a model change": the candidate model answers the agent's own requests.
    Check,
}

impl Scope {
    pub fn as_str(self) -> &'static str {
        match self {
            Scope::Proposals => "proposals",
            Scope::Check => "check",
        }
    }
    pub fn parse(s: &str) -> Option<Scope> {
        match s.trim().to_ascii_lowercase().as_str() {
            "proposals" => Some(Scope::Proposals),
            "check" => Some(Scope::Check),
            _ => None,
        }
    }
    /// What the customer is agreeing to, in words.
    pub fn plain(self) -> &'static str {
        match self {
            Scope::Proposals => "rule suggestions (excerpts of your code and docs are sent)",
            Scope::Check => "model-change checks (your agent's requests and tool results are sent)",
        }
    }
}

/// One recorded agreement.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Grant {
    pub scope: Scope,
    /// Provider host (`host` or `host:port`), lower case.
    pub host: String,
    /// What was agreed, in words, as it was shown.
    pub what: String,
    /// Unix seconds.
    pub granted_at: u64,
}

/// Why a hosted call is allowed.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Basis {
    /// `--allow-hosted-model` for this run.
    Flag,
    /// `GEO_MODEL_CONSENT` names the scope.
    Env,
    /// Stored in the Geometer home.
    Stored(Grant),
}

/// `<home>/model-consent.json`.
pub fn file(home: &Path) -> PathBuf {
    home.join("model-consent.json")
}

/// Scopes named by `GEO_MODEL_CONSENT` (comma-separated `proposals`, `check`).
pub fn env_scopes() -> Vec<Scope> {
    std::env::var("GEO_MODEL_CONSENT").map(|v| v.split(',').filter_map(Scope::parse).collect()).unwrap_or_default()
}

/// Every stored agreement (empty when none or unreadable).
pub fn list(home: &Path) -> Vec<Grant> {
    std::fs::read(file(home)).ok().and_then(|b| serde_json::from_slice(&b).ok()).unwrap_or_default()
}

fn save(home: &Path, grants: &[Grant]) -> Result<(), String> {
    std::fs::create_dir_all(home).map_err(|e| format!("cannot write the model consent: {e}"))?;
    let tmp = file(home).with_extension("json.tmp");
    let bytes = serde_json::to_vec_pretty(grants).map_err(|e| e.to_string())?;
    std::fs::write(&tmp, bytes)
        .and_then(|_| std::fs::rename(&tmp, file(home)))
        .map_err(|e| format!("cannot write the model consent: {e}"))
}

/// Record that the customer agreed to send `scope` data to `host`. Replaces an earlier
/// agreement for the same scope and host.
pub fn grant(home: &Path, scope: Scope, host: &str) -> Result<Grant, String> {
    let host = host.trim().to_ascii_lowercase();
    if host.is_empty() {
        return Err("no provider host to allow".into());
    }
    let g = Grant {
        scope,
        what: format!("send {} to {host}", scope.plain()),
        host: host.clone(),
        granted_at: std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|d| d.as_secs())
            .unwrap_or(0),
    };
    let mut all = list(home);
    all.retain(|x| !(x.scope == scope && x.host == host));
    all.push(g.clone());
    save(home, &all)?;
    Ok(g)
}

/// Withdraw an agreement; whether there was one.
pub fn revoke(home: &Path, scope: Scope, host: &str) -> Result<bool, String> {
    let host = host.trim().to_ascii_lowercase();
    let mut all = list(home);
    let before = all.len();
    all.retain(|x| !(x.scope == scope && x.host == host));
    if all.len() == before {
        return Ok(false);
    }
    save(home, &all)?;
    Ok(true)
}

/// Whether a hosted call for `scope` to `host` is allowed, and why. `flag` is the
/// per-run `--allow-hosted-model`.
pub fn check(home: Option<&Path>, scope: Scope, host: &str, flag: bool) -> Option<Basis> {
    if flag {
        return Some(Basis::Flag);
    }
    if env_scopes().contains(&scope) {
        return Some(Basis::Env);
    }
    let host = host.to_ascii_lowercase();
    home.and_then(|h| list(h).into_iter().find(|g| g.scope == scope && g.host == host)).map(Basis::Stored)
}

/// The refusal, in plain words, with how to allow it.
pub fn refusal(scope: Scope, host: &str, model: &str) -> String {
    format!(
        "{model} runs at {host}, outside this machine: using it sends text from your project (for {}) to that provider. \
         Nothing was sent. To allow it, choose it in the Geometer app (Model settings), or from the command line pass \
         --allow-hosted-model, or in CI set GEO_MODEL_CONSENT={}",
        scope.plain(),
        scope.as_str()
    )
}
