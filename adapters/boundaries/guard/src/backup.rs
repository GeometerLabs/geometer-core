//! Backup and restore of a Guard's store and evidence (M5, ADR-0041), checked with geo-verify.
//!
//! A backup directory holds:
//! - `state.db`: a consistent copy of the store (SQLite `VACUUM INTO`);
//! - `evidence/`: the ledger files, copied while this process's appends are held back;
//! - `anchor.json`: a signed checkpoint of the ledger taken just before the copy, and
//!   `evidence-pack.json`: the ledger exported up to that checkpoint;
//! - `backup.json`: the manifest (every file with its sha256 and size, the store's schema version,
//!   the anchor's sequence) and the verification result.
//!
//! Verification uses the independent verifier (`geo_verify::verify_pack`, the same code as the
//! shipped `geo-verify` program) against the anchor: a backup is reported VERIFIED only when the
//! exported entries up to the anchor check out. A restore checks the manifest's digests, puts the
//! files back (the current ones are kept beside them), opens the store (schema and integrity
//! check), and verifies the restored ledger against the backup's anchor. Keep a copy of
//! `anchor.json` somewhere else: verification is only as independent as where the anchor is kept.

use crate::config::Config;
use crate::store::SqliteStore;
use geo_contracts::*;
use geo_evidence::Ledger;
use serde_json::{Value as J, json};
use sha2::{Digest as _, Sha256};
use std::path::{Path, PathBuf};

fn sha_file(p: &Path) -> Result<(String, u64), String> {
    let b = std::fs::read(p).map_err(|e| format!("{}: {e}", p.display()))?;
    Ok((hex::encode(Sha256::digest(&b)), b.len() as u64))
}

fn copy_dir(from: &Path, to: &Path) -> Result<(), String> {
    std::fs::create_dir_all(to).map_err(|e| format!("{}: {e}", to.display()))?;
    for e in std::fs::read_dir(from).map_err(|e| format!("{}: {e}", from.display()))?.flatten() {
        let p = e.path();
        let t = to.join(e.file_name());
        if p.is_dir() {
            copy_dir(&p, &t)?;
        } else {
            std::fs::copy(&p, &t).map_err(|e| format!("{}: {e}", p.display()))?;
        }
    }
    Ok(())
}

fn files(root: &Path, under: &Path, out: &mut Vec<PathBuf>) {
    for e in std::fs::read_dir(under).into_iter().flatten().flatten() {
        let p = e.path();
        if p.is_dir() {
            files(root, &p, out);
        } else if let Ok(rel) = p.strip_prefix(root) {
            out.push(rel.to_path_buf());
        }
    }
}

fn evidence_dir(state: &Path) -> PathBuf {
    state
        .parent()
        .map(|p| if p.as_os_str().is_empty() { Path::new(".") } else { p })
        .unwrap_or(Path::new("."))
        .join("evidence")
}

/// Verify an exported pack against an anchor with the independent verifier.
pub fn verify_pack_files(pack: &Path, anchor: &Path) -> Result<geo_verify::Report, String> {
    let p = std::fs::read(pack).map_err(|e| format!("{}: {e}", pack.display()))?;
    let a = std::fs::read(anchor).map_err(|e| format!("{}: {e}", anchor.display()))?;
    geo_verify::verify_bytes(&p, &[a])
}

fn verdict(r: &geo_verify::Report) -> &'static str {
    match r.exit_code() {
        0 => "VERIFIED",
        1 => "INVALID",
        2 => "INCOMPLETE",
        _ => "UNVERIFIABLE",
    }
}

/// Make a backup. `ledger` is the open ledger (a running Guard holds its appends back with `pause`
/// for the duration); `tenant` its tenant.
pub fn backup(
    store: &SqliteStore,
    ledger: Option<&Ledger>,
    evidence_root: Option<&Path>,
    tenant: &str,
    to: &Path,
    now: u64,
) -> Result<J, String> {
    if to.exists() && std::fs::read_dir(to).map(|mut d| d.next().is_some()).unwrap_or(false) {
        return Err(format!("{} is not empty: a backup goes into a new or empty folder", to.display()));
    }
    std::fs::create_dir_all(to).map_err(|e| format!("{}: {e}", to.display()))?;
    store.snapshot_to(&to.join("state.db")).map_err(|e| e.to_string())?;
    let mut anchor_seq = None;
    let mut verification = json!({"result": "no evidence recorded yet: nothing to verify"});
    if let (Some(l), Some(root)) = (ledger, evidence_root)
        && l.head(tenant).map_err(|e| e.to_string())?.is_some()
    {
        let a = l.anchor(tenant, "taken by geo-guard backup").map_err(|e| e.to_string())?;
        anchor_seq = Some(a.checkpoint.seq);
        std::fs::write(to.join("anchor.json"), a.encode()).map_err(|e| e.to_string())?;
        copy_dir(root, &to.join("evidence"))?;
        let pack = geo_evidence::export::pack(
            l,
            &geo_evidence::Access::Operator,
            tenant,
            &geo_evidence::export::ExportOptions { from_seq: None, to_seq: Some(a.checkpoint.seq) },
        )
        .map_err(|e| e.to_string())?;
        std::fs::write(to.join("evidence-pack.json"), pack.encode()).map_err(|e| e.to_string())?;
        let r = verify_pack_files(&to.join("evidence-pack.json"), &to.join("anchor.json"))?;
        verification = json!({"result": verdict(&r), "detail": r.to_json()});
    }
    let mut all = vec![];
    files(to, to, &mut all);
    all.sort();
    let mut listed = vec![];
    for f in &all {
        let (sha, size) = sha_file(&to.join(f))?;
        listed.push(json!({"path": f.to_string_lossy(), "sha256": sha, "size": size}));
    }
    // The copy has the live store's schema (opening the copy would change it after its digest).
    let schema = store.schema_version().map_err(|e| e.to_string())?;
    let manifest = json!({
        "format": "geo-guard-backup/1",
        "created_ms": now.to_string(),
        "tenant": tenant,
        "store_schema": schema,
        "anchor_seq": anchor_seq.map(|s| s.to_string()),
        "files": listed,
        "verification": verification,
        "note": "Keep a copy of anchor.json somewhere else: verification is only as independent as where the anchor is kept.",
    });
    std::fs::write(to.join("backup.json"), serde_json::to_vec_pretty(&manifest).unwrap_or_default())
        .map_err(|e| e.to_string())?;
    Ok(manifest)
}

/// What a Guard on PostgreSQL says when asked to back up or restore: the state is the database's, so its own
/// tools do it (ADR-0052 slice 8b). The evidence ledger joins the backup in slice 10.
pub const POSTGRES_BACKUP: &str = "this Guard keeps its state in PostgreSQL, so the backup is two things: the database's own (take a dump with pg_dump, or use point-in-time recovery, and restore with the database's tools; Guard does not copy the database), and the evidence ledger the ledger writer keeps on its volume (copy the writer's evidence folder, and keep its anchor, fetched with GET /anchor on the writer, somewhere else). Evidence entries still waiting in the database's outbox are in the dump, and the writer appends them when it runs again";

/// Make a backup of a stopped Guard from its configuration.
pub fn backup_offline(cfg: &Config, to: &Path, now: u64) -> Result<J, String> {
    if cfg.database_url.is_some() {
        return Err(POSTGRES_BACKUP.into());
    }
    let store = SqliteStore::open(&cfg.state, None).map_err(|e| e.to_string())?;
    let root = evidence_dir(&cfg.state);
    let ledger = if root.exists() { Ledger::open(&root).ok() } else { None };
    backup(&store, ledger.as_ref(), Some(&root), &cfg.tenant, to, now)
}

/// Whether a Guard answers on the configured admin address.
fn running(cfg: &Config) -> bool {
    use std::net::ToSocketAddrs;
    cfg.admin_listen
        .to_socket_addrs()
        .ok()
        .and_then(|mut a| a.next())
        .filter(|a| a.port() != 0)
        .is_some_and(|a| std::net::TcpStream::connect_timeout(&a, std::time::Duration::from_millis(300)).is_ok())
}

/// Restore a backup into a stopped Guard's place, then check it (M5).
pub fn restore(cfg: &Config, from: &Path, now: u64) -> Result<J, String> {
    if cfg.database_url.is_some() {
        return Err(POSTGRES_BACKUP.into());
    }
    if running(cfg) {
        return Err("this Guard is running: stop it first (a restore replaces the store it is using)".into());
    }
    let manifest: J =
        serde_json::from_slice(&std::fs::read(from.join("backup.json")).map_err(|e| format!("backup.json: {e}"))?)
            .map_err(|e| format!("backup.json: {e}"))?;
    if manifest["format"] != "geo-guard-backup/1" {
        return Err("not a Guard backup (backup.json has another format)".into());
    }
    if manifest["tenant"].as_str() != Some(cfg.tenant.as_str()) {
        return Err(format!(
            "this backup is of tenant {}, this Guard serves {}",
            manifest["tenant"].as_str().unwrap_or("?"),
            cfg.tenant
        ));
    }
    // Every file must be exactly what was backed up.
    for f in manifest["files"].as_array().cloned().unwrap_or_default() {
        let p = from.join(f["path"].as_str().unwrap_or(""));
        let (sha, _) = sha_file(&p)?;
        if Some(sha.as_str()) != f["sha256"].as_str() {
            return Err(format!("{} changed since the backup was made: not restored", p.display()));
        }
    }
    let keep = format!("before-restore-{now}");
    let state = &cfg.state;
    let ev = evidence_dir(state);
    for suffix in ["", "-wal", "-shm"] {
        let p = PathBuf::from(format!("{}{suffix}", state.display()));
        if p.exists() {
            std::fs::rename(&p, PathBuf::from(format!("{}.{keep}", p.display()))).map_err(|e| e.to_string())?;
        }
    }
    if ev.exists() {
        std::fs::rename(&ev, ev.with_file_name(format!("evidence.{keep}"))).map_err(|e| e.to_string())?;
    }
    std::fs::copy(from.join("state.db"), state).map_err(|e| e.to_string())?;
    if from.join("evidence").exists() {
        copy_dir(&from.join("evidence"), &ev)?;
    }
    let store = SqliteStore::open(state, None).map_err(|e| format!("the restored store does not open: {e}"))?;
    let schema = store.schema_version().map_err(|e| e.to_string())?;
    let mut verification = json!({"result": "no evidence in the backup: nothing to verify"});
    if from.join("anchor.json").exists() {
        let l = Ledger::open(&ev).map_err(|e| e.to_string())?;
        let anchor = Anchor::decode(&std::fs::read(from.join("anchor.json")).map_err(|e| e.to_string())?)
            .map_err(|e| format!("anchor.json: {e}"))?;
        let pack = geo_evidence::export::pack(
            &l,
            &geo_evidence::Access::Operator,
            &cfg.tenant,
            &geo_evidence::export::ExportOptions { from_seq: None, to_seq: Some(anchor.checkpoint.seq) },
        )
        .map_err(|e| e.to_string())?;
        let out = state.with_file_name(format!("restored-pack-{now}.json"));
        std::fs::write(&out, pack.encode()).map_err(|e| e.to_string())?;
        let r = verify_pack_files(&out, &from.join("anchor.json"))?;
        verification = json!({"result": verdict(&r), "detail": r.to_json(), "pack": out.to_string_lossy()});
    }
    Ok(json!({
        "restored_from": from.to_string_lossy(),
        "store_schema": schema,
        "previous_files_kept_as": keep,
        "verification": verification,
        "next": "Start the Guard again. Calls it admitted after the backup are not in the restored store: check the provider for effects made since (the intents it knew about are in the earlier files).",
    }))
}
