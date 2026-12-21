//! Reload without a restart (ADR-0052 slice 4). Credentials, secrets, approvers and roles, the upstream timeout and
//! the provider's certificates change while Guard runs; anything else is left as it was and reported as needing a
//! rolling restart. A reload is all or nothing: a file that does not load, or a certificate that does not parse,
//! changes nothing.

use crate::config::Config;
use crate::engine::Guard;
use serde_json::{Value as J, json};
use std::path::{Path, PathBuf};

/// What a reload did, in words.
#[derive(Debug, Clone)]
pub struct ReloadReport {
    /// Changes now in force.
    pub applied: Vec<String>,
    /// Changes in the file that need a rolling restart; the running value is unchanged.
    pub needs_restart: Vec<String>,
    /// The tripwires, run again after the reload (`selfcheck`): passed N of M, and what failed.
    pub tripwires: Option<J>,
}

impl ReloadReport {
    pub fn to_json(&self) -> J {
        let message = match (self.applied.is_empty(), self.needs_restart.is_empty()) {
            (true, true) => "nothing changed".to_string(),
            (false, true) => format!("applied {} change(s); no restart needed", self.applied.len()),
            (true, false) => format!(
                "nothing could be applied live; {} change(s) need a rolling restart and were not applied",
                self.needs_restart.len()
            ),
            (false, false) => format!(
                "applied {} change(s); {} more need a rolling restart and were not applied",
                self.applied.len(),
                self.needs_restart.len()
            ),
        };
        json!({"applied": self.applied, "needs_restart": self.needs_restart, "refused": self.needs_restart, "message": message, "tripwires": self.tripwires})
    }
}

impl Guard {
    /// Remember the file this Guard was started from, so a reload can read it again.
    pub fn set_config_path(&self, p: PathBuf) {
        *self.config_path.lock().unwrap_or_else(|e| e.into_inner()) = Some(p);
    }

    pub fn config_path(&self) -> Option<PathBuf> {
        self.config_path.lock().unwrap_or_else(|e| e.into_inner()).clone()
    }

    /// Read the configuration file again and apply what can change live.
    pub fn reload_from_file(&self) -> Result<ReloadReport, String> {
        let path = self.config_path().ok_or("this Guard was not started from a file, so there is nothing to reload")?;
        let new = Config::load(Path::new(&path))
            .map_err(|e| format!("the file does not load, so the running configuration is unchanged: {e}"))?;
        self.reload(&new)
    }

    /// Apply the live part of `new`. The settings that need a restart keep their running values.
    pub fn reload(&self, new: &Config) -> Result<ReloadReport, String> {
        let _one_at_a_time = self.reload_lock.lock().unwrap_or_else(|e| e.into_inner());
        let old = self.cfg();
        // A file that changes the tool to one the policy in force does not name could not start again: a restart would
        // refuse it, and the Guard would then be down for a typo. Refuse it now, with nothing applied. (A reload that
        // leaves the tool alone is not refused for a policy that is already wrong: it must still be able to rotate a
        // credential, and its tripwires below report that the Guard is failing.)
        if new.tool != old.tool
            && let Ok(Some(active)) = self.store.active()
            && let Some(m) = crate::selfcheck::tool_mismatch("the policy in force", &active.bundle, &new.tool)
        {
            return Err(format!(
                "the reload changes nothing: {m}. Change the tool and the bundle together, with a restart"
            ));
        }
        // ADR-0070: a file that drops the licence block from a Guard that serves a shop could not start again in a
        // release, so it is refused now, with nothing applied.
        if new.licence.is_none()
            && let Ok(Some(active)) = self.store.active()
            && let Some(m) = crate::licence::block_missing(&active.bundle, false)
        {
            return Err(format!("the reload changes nothing: {m}"));
        }
        let diff = old.diff(new);
        let merged = old.with_live(new);
        // Re-read the provider's certificates even when the setting is unchanged: the file under the same name may
        // have been replaced.
        let certs = merged.upstream_tls.is_some();
        merged.validate().map_err(|e| format!("the running configuration is unchanged: {e}"))?;
        let upstream = Self::build_upstream(&merged).map_err(|e| {
            format!("the provider's certificates do not load, so the running configuration is unchanged: {e}")
        })?;
        self.seed_directory(&merged, (self.clock)()).map_err(|e| format!("approvers and roles: {e}"))?;
        self.upstream.replace(upstream);
        *self.cfg.write().unwrap_or_else(|e| e.into_inner()) = std::sync::Arc::new(merged);
        // The licence block may have changed (B13): its files are read again under it at once.
        self.refresh_licence();
        let mut applied = diff.live;
        if certs && !applied.iter().any(|a| a.starts_with("upstream_tls")) {
            applied.push("upstream_tls re-read".into());
        }
        // The policy and the routes did not change, but the configuration did: check the Guard still protects.
        self.run_tripwires("reload");
        let report = ReloadReport { applied, needs_restart: diff.restart, tripwires: Some(self.tripwire_status()) };
        let _ = self.evidence.control(
            "config_reload",
            json!({"applied": report.applied, "needs_restart": report.needs_restart}),
            (self.clock)(),
        );
        Ok(report)
    }
}
