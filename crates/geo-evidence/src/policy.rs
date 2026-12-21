//! The ledger's retention, key and copy policy (plan 9.3 M6), kept in
//! `policy.json` at the ledger root. Each section is separate on purpose:
//! how long payloads are kept is not how often keys change, and neither is
//! where copies of the record's state are kept.
//!
//! Defaults keep everything (nothing is deleted unless a person sets a
//! retention limit), rotate the signing key every 90 days, start a new
//! payload data key every 30 days (so a time limit can destroy whole keys),
//! archive all but the newest 8 segments, and keep no second copy until a
//! person chooses a place for it.

use crate::{Result, write_atomic};
use serde_json::{Value as J, json};
use std::path::{Path, PathBuf};

pub const DAY_MS: u64 = 24 * 60 * 60 * 1000;

#[derive(Debug, Clone, PartialEq)]
pub struct Policy {
    /// Payloads (the retained arguments and policy bundles): deleted when older
    /// than this many days. None: kept until someone removes them.
    pub payload_max_age_days: Option<u64>,
    /// Payloads: the oldest are deleted while the tenant's payloads take more bytes than this.
    pub payload_max_bytes: Option<u64>,
    /// Entries: segments beyond the newest N are moved to `archive/` (still part of the record).
    pub keep_active_segments: Option<usize>,
    /// Entries: archived segments older than this many days are removed, leaving a recorded gap.
    pub archived_max_age_days: Option<u64>,
    /// The signing key is replaced when it is older than this many days.
    pub signing_rotate_days: Option<u64>,
    /// A new payload data key is started when the current one is older than this.
    pub data_key_rotate_days: Option<u64>,
    /// Copies of each checkpoint (anchors) go here automatically. None: off.
    pub anchor_dir: Option<PathBuf>,
    /// The kept copy is called out of date after this many hours, or this many newer entries.
    pub anchor_stale_hours: u64,
    pub anchor_stale_entries: u64,
}

impl Default for Policy {
    fn default() -> Self {
        Policy {
            payload_max_age_days: None,
            payload_max_bytes: None,
            keep_active_segments: Some(8),
            archived_max_age_days: None,
            signing_rotate_days: Some(90),
            data_key_rotate_days: Some(30),
            anchor_dir: None,
            anchor_stale_hours: 7 * 24,
            anchor_stale_entries: 500,
        }
    }
}

fn opt_u64(v: &J, k: &str, d: Option<u64>) -> Option<u64> {
    match v.get(k) {
        Some(J::Null) => None,
        Some(x) => x.as_u64().or(d),
        None => d,
    }
}

impl Policy {
    pub fn path(root: &Path) -> PathBuf {
        root.join("policy.json")
    }

    /// The policy of a ledger root (defaults for anything not set).
    pub fn load(root: &Path) -> Policy {
        let d = Policy::default();
        let Some(v) = std::fs::read(Self::path(root)).ok().and_then(|b| serde_json::from_slice::<J>(&b).ok()) else {
            return d;
        };
        let p = &v["payloads"];
        let e = &v["entries"];
        let k = &v["keys"];
        let a = &v["anchors"];
        Policy {
            payload_max_age_days: opt_u64(p, "max_age_days", d.payload_max_age_days),
            payload_max_bytes: opt_u64(p, "max_bytes", d.payload_max_bytes),
            keep_active_segments: opt_u64(e, "keep_active_segments", d.keep_active_segments.map(|x| x as u64))
                .map(|x| x.max(1) as usize),
            archived_max_age_days: opt_u64(e, "archived_max_age_days", d.archived_max_age_days),
            signing_rotate_days: opt_u64(k, "signing_rotate_days", d.signing_rotate_days),
            data_key_rotate_days: opt_u64(k, "data_key_rotate_days", d.data_key_rotate_days),
            anchor_dir: a["dir"].as_str().filter(|s| !s.is_empty()).map(PathBuf::from),
            anchor_stale_hours: a["stale_after_hours"].as_u64().unwrap_or(d.anchor_stale_hours),
            anchor_stale_entries: a["stale_after_entries"].as_u64().unwrap_or(d.anchor_stale_entries),
        }
    }

    pub fn to_json(&self) -> J {
        json!({
            "v": 1,
            "payloads": {"max_age_days": self.payload_max_age_days, "max_bytes": self.payload_max_bytes},
            "entries": {"keep_active_segments": self.keep_active_segments, "archived_max_age_days": self.archived_max_age_days},
            "keys": {"signing_rotate_days": self.signing_rotate_days, "data_key_rotate_days": self.data_key_rotate_days},
            "anchors": {"dir": self.anchor_dir.as_ref().map(|p| p.to_string_lossy().into_owned()),
                "stale_after_hours": self.anchor_stale_hours, "stale_after_entries": self.anchor_stale_entries},
        })
    }

    pub fn save(&self, root: &Path) -> Result<()> {
        std::fs::create_dir_all(root)?;
        write_atomic(&Self::path(root), serde_json::to_vec_pretty(&self.to_json())?.as_slice(), false)
    }

    /// The policy in plain words, for status.
    pub fn plain(&self) -> Vec<String> {
        let mut v = vec![];
        v.push(match (self.payload_max_age_days, self.payload_max_bytes) {
            (None, None) => "Retained call details are kept until you remove them.".to_string(),
            (Some(d), None) => format!("Retained call details are removed after {d} days."),
            (None, Some(b)) => {
                format!("The oldest retained call details are removed beyond {} in total.", bytes_words(b))
            }
            (Some(d), Some(b)) => format!(
                "Retained call details are removed after {d} days, and the oldest beyond {} in total.",
                bytes_words(b)
            ),
        });
        if let Some(d) = self.archived_max_age_days {
            v.push(format!("Archived parts of the record are removed after {d} days; the removal stays visible."));
        }
        if let Some(d) = self.signing_rotate_days {
            v.push(format!("The signing key is replaced every {d} days."));
        }
        v
    }
}

fn bytes_words(b: u64) -> String {
    if b >= 1 << 30 {
        format!("{:.1} GB", b as f64 / (1u64 << 30) as f64)
    } else if b >= 1 << 20 {
        format!("{:.1} MB", b as f64 / (1u64 << 20) as f64)
    } else {
        format!("{b} bytes")
    }
}

impl From<serde_json::Error> for crate::EvidenceError {
    fn from(e: serde_json::Error) -> Self {
        crate::EvidenceError::Invalid(e.to_string())
    }
}
