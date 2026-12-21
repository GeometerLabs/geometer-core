//! Assessment reports (plan sections 10.2 and 10.3, ADR-0046): generation,
//! storage, explanation, export, local verification and status.
//!
//! - **Create** ([`create`]): from a finished check only (`assemble`), signed
//!   with this computer's own key (the Prove key in `<home>/evidence/keys`;
//!   unsigned and saying so if that key is missing), validated, then issued:
//!   every object is published to the content-addressed store first, and one
//!   transaction then attaches them and writes the index row, the signed
//!   `issued` status event and, for an earlier version of the same subject
//!   and rule set, its `superseded` event. A failure before that transaction
//!   leaves nothing listed. Issuance is serialized by a file lock and is
//!   idempotent per check: creating again returns the same report, so the
//!   CLI, the workspace, Desktop and `geo ci` show the same id.
//! - **Index**: rows in `assessments` (immutable) name the project, check,
//!   subject revision, rule set (a digest of the rule ids and digests) and a
//!   version per (project, subject, rule set). Nothing is ever overwritten.
//! - **Explain**: the HTML and Markdown pages are rendered once at issuance
//!   from the manifest and stored; the same manifest renders the same bytes.
//! - **Export** ([`export`]): a directory with `bundle.json`, the assessment,
//!   the pages, the evidence files that may leave this computer, a fresh
//!   signed status, this computer's public key and key log and a README.
//!   Private evidence stays home unless the owner asks for it; anything that
//!   looks like a secret is withheld either way. A public copy is a separate
//!   redacted derivative with its own id; the original's bytes never change.
//!   Nothing is written into the project or committed anywhere.
//! - **Status**: append-only signed events (issued, superseded, invalidated,
//!   withdrawn) per report, plus a signed statement of the chain when status
//!   is handed out. Deleting evidence records a limitation and, for required
//!   evidence, an `invalidated (evidence_deleted)` event; results are never
//!   rewritten. A changed project is reported at read time as no longer
//!   matching, never by editing the report.
//! - **Verify**: the standalone verifier's library (`geo_verify::assessment`)
//!   with a trust policy the person chooses; this computer's own key is a
//!   self-signed issuer, never an independent one.
//! - **Online status lookup** is not built: [`StatusSource`] is the interface
//!   and the only implementation reads this computer's own store.

mod assemble;
pub mod render;
pub mod secrets;

pub use assemble::scrub_manifest;

use crate::app::{self, jobs};
use crate::home::Home;
use anyhow::{Context, Result, anyhow, bail};
use geo_contracts::assessment::{self as a, Expected};
use geo_contracts::*;
use serde::{Deserialize, Serialize};
use serde_json::{Value as J, json};
use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

/// Index rows, one per issued report (immutable).
pub const NS_INDEX: &str = "assessments";
/// Signed status events, `<id>/<seq>` (immutable).
pub const NS_STATUS: &str = "assessment-status";
/// Preservation renewals, `<id>/<seq>` (immutable).
pub const NS_RENEWALS: &str = "assessment-renewals";
/// Evidence removed after issuance, `<id>/<evidence id>`.
pub const NS_FORGOTTEN: &str = "assessment-forgotten";

/// One issued report, as indexed.
#[derive(Serialize, Deserialize, Clone, Debug, PartialEq)]
pub struct Issued {
    pub id: String,
    pub project: String,
    pub project_name: String,
    pub check: String,
    /// The subject's revision digest.
    pub subject: String,
    /// Digest of the sorted rule ids and digests.
    pub ruleset: String,
    /// 1, 2, ... per (project, subject, rule set).
    pub version: u64,
    pub issued_ms: u64,
    /// `assessment` or `redacted_derivative`.
    pub artifact: String,
    pub derived_from: Option<String>,
    pub outcome: String,
    pub signed: bool,
    /// Store objects: the canonical SystemAssessment, provenance and the two pages.
    pub assessment: String,
    pub provenance: String,
    pub html: String,
    pub markdown: String,
    /// Evidence id to store digest.
    pub evidence: BTreeMap<String, String>,
}

/// Stages of issuance, for tests that interrupt it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Stage {
    Assembled,
    ObjectsPublished,
}

fn now_ms() -> u64 {
    jobs::now_ms()
}

fn lock(home: &Home) -> Result<std::fs::File> {
    let f =
        std::fs::OpenOptions::new().create(true).truncate(false).write(true).open(home.dir.join("assessments.lock"))?;
    f.lock()?;
    Ok(f)
}

fn keys(home: &Home) -> Result<geo_evidence::keys::Keys> {
    geo_evidence::keys::Keys::open(&crate::prove::host_root(home)).map_err(|e| anyhow!(e.to_string()))
}

/// Sign `message` with this computer's key: the single place the issuer key
/// is used (key custody belongs to geo-evidence).
fn sign_bytes(home: &Home, message: &[u8]) -> Result<(Id, Vec<u8>)> {
    keys(home)?.sign(message).map_err(|e| anyhow!(e.to_string()))
}

/// This computer's current signing key as a trusted-key record (for a key
/// file to hand to someone, and for verifying here).
pub fn own_key(home: &Home) -> Result<AssessmentTrustedKey> {
    let k = keys(home)?;
    let (id, _) = k.sign(b"geo-assessment-key-probe/1\n").map_err(|e| anyhow!(e.to_string()))?;
    let pk = hex::decode(k.public_key(id.as_str()).map_err(|e| anyhow!(e.to_string()))?)?;
    Ok(AssessmentTrustedKey {
        key: id,
        suite: Id::new(a::SUITE_ED25519).expect("valid id"),
        algorithm: Id::new(a::ALG_ED25519).expect("valid id"),
        public_key: Bytes(pk),
        label: format!("this computer's own Geometer key ({})", home.host_id),
    })
}

/// How a report is signed (C4, ADR-0038): `classical` (ed25519, the default)
/// or `hybrid` (ed25519 and ML-DSA-65, both required; larger files). The
/// profile is inside the report's id, so it is chosen before assembly.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum Profile {
    #[default]
    Classical,
    Hybrid,
}

impl Profile {
    pub fn parse(s: &str) -> Result<Profile> {
        match s {
            "classical" => Ok(Profile::Classical),
            "hybrid" => Ok(Profile::Hybrid),
            _ => bail!("unknown signature profile {s}: use classical or hybrid"),
        }
    }

    fn policy(self) -> &'static str {
        match self {
            Profile::Classical => a::POLICY_LOCAL_ED25519,
            Profile::Hybrid => a::POLICY_LOCAL_HYBRID,
        }
    }

    fn suites(self) -> &'static [&'static str] {
        match self {
            Profile::Classical => &[a::SUITE_ED25519],
            Profile::Hybrid => &[a::SUITE_ED25519, geo_verify::suite::ML_DSA_65],
        }
    }
}

/// This computer's current ML-DSA-65 key as a trusted-key record, if it has one.
fn own_ml_dsa_key(home: &Home) -> Result<Option<AssessmentTrustedKey>> {
    let ml = geo_verify::suite::ML_DSA_65;
    let k = keys(home)?;
    let Some(info) = k.list().map_err(|e| anyhow!(e.to_string()))?.into_iter().find(|i| i.current && i.suite == ml)
    else {
        return Ok(None);
    };
    Ok(Some(AssessmentTrustedKey {
        key: Id::new(info.id)?,
        suite: Id::new(ml)?,
        algorithm: Id::new(geo_verify::suite::suite(ml).map_or("ml-dsa-65", |s| s.algorithm))?,
        public_key: Bytes(hex::decode(&info.public_key)?),
        label: format!("this computer's own Geometer ML-DSA-65 key ({})", home.host_id),
    }))
}

/// This computer's ML-DSA-65 key, made on first use (a key-log event signed by
/// the current keys). Making it does not change the profile the evidence
/// record requires; only this report is signed with it.
fn ensure_ml_dsa_key(home: &Home) -> Result<AssessmentTrustedKey> {
    if let Some(k) = own_ml_dsa_key(home)? {
        return Ok(k);
    }
    keys(home)?
        .rotate_suite(geo_verify::suite::ML_DSA_65, "first ML-DSA-65 key, for a hybrid assessment report")
        .map_err(|e| anyhow!(e.to_string()))?;
    own_ml_dsa_key(home)?.ok_or_else(|| anyhow!("the new ML-DSA-65 key is not on this computer"))
}

/// Every key of this computer's that may sign a report: the ed25519 key and,
/// when it has one, the ML-DSA-65 key. Used for key hints and local checks.
pub fn own_keys(home: &Home) -> Vec<AssessmentTrustedKey> {
    let mut v: Vec<AssessmentTrustedKey> = own_key(home).into_iter().collect();
    if let Ok(Some(k)) = own_ml_dsa_key(home) {
        v.push(k);
    }
    v
}

/// Sign a report under each of `suites` with this computer's current key of
/// that suite (key custody stays in geo-evidence).
fn sign_assessment(home: &Home, aid: &Id, suites: &[&str]) -> Result<Vec<AssessmentSignature>> {
    if suites.is_empty() {
        return Ok(vec![]);
    }
    let sigs = keys(home)?
        .sign_suites(suites, |suite, alg, key| a::signature_message(aid, &entry(suite, alg, key.clone())))
        .map_err(|e| anyhow!(e.to_string()))?;
    Ok(sigs
        .into_iter()
        .map(|s| AssessmentSignature { suite: s.suite, algorithm: s.algorithm, key: s.key, signature: s.signature })
        .collect())
}

/// This computer's key log (rotation and revocation of its keys).
pub fn own_key_log(home: &Home) -> Result<Vec<KeyEvent>> {
    keys(home)?.events().map_err(|e| anyhow!(e.to_string()))
}

fn entry(suite: &str, alg: &str, key: Id) -> AssessmentSignature {
    AssessmentSignature {
        suite: Id::new(suite).expect("valid id"),
        algorithm: Id::new(alg).expect("valid id"),
        key,
        signature: Bytes(vec![]),
    }
}

fn sign_status(home: &Home, record: &Digest, assessment: &Id) -> Vec<AssessmentSignature> {
    let Ok(k) = own_key(home) else { return vec![] };
    let mut s = entry(a::SUITE_ED25519, a::ALG_ED25519, k.key);
    let msg = a::status_signature_message(record, assessment, &s);
    match sign_bytes(home, &msg) {
        Ok((kid, sig)) if kid == s.key => {
            s.signature = Bytes(sig);
            vec![s]
        }
        _ => vec![],
    }
}

fn ruleset(m: &AssessmentManifest) -> Digest {
    let mut v: Vec<String> = m.rules.iter().map(|r| format!("{}={}", r.rule.id, r.rule.digest)).collect();
    v.sort();
    Digest::of(v.join("\n").as_bytes())
}

fn subject_of(m: &AssessmentManifest) -> String {
    m.subject
        .revision
        .as_ref()
        .map(|r| r.digest.to_string())
        .or_else(|| m.subject.build.as_ref().map(|b| b.to_string()))
        .unwrap_or_default()
}

pub fn list_all(home: &Home) -> Result<Vec<Issued>> {
    let mut v: Vec<Issued> =
        home.store.list_kv(NS_INDEX)?.into_iter().filter_map(|(_, b)| serde_json::from_slice(&b).ok()).collect();
    v.sort_by(|a, b| b.issued_ms.cmp(&a.issued_ms).then(b.id.cmp(&a.id)));
    Ok(v)
}

pub fn get(home: &Home, id: &str) -> Result<Issued> {
    let b = home.store.get_kv(NS_INDEX, id)?.with_context(|| format!("no assessment report {id}"))?;
    Ok(serde_json::from_slice(&b)?)
}

/// The stored assessment of an index row.
pub fn assessment(home: &Home, row: &Issued) -> Result<SystemAssessment> {
    let d = Digest::parse(&row.assessment).context("stored digest")?;
    let b = home.store.read(&d).map_err(|e| anyhow!("the report's own record is unavailable: {e}"))?;
    a::decode_assessment(&b).map_err(|e| anyhow!("the stored report does not validate: {e}"))
}

fn events(home: &Home, id: &str) -> Result<Vec<AssessmentStatusEvent>> {
    let prefix = format!("{id}/");
    let mut v: Vec<(String, AssessmentStatusEvent)> = home
        .store
        .list_kv(NS_STATUS)?
        .into_iter()
        .filter(|(k, _)| k.starts_with(&prefix))
        .filter_map(|(k, b)| AssessmentStatusEvent::decode(&b).ok().map(|e| (k, e)))
        .collect();
    v.sort_by(|a, b| a.0.cmp(&b.0));
    Ok(v.into_iter().map(|(_, e)| e).collect())
}

fn status_key(id: &str, seq: u64) -> String {
    format!("{id}/{seq:08}")
}

/// The next status event of `id` after `prev` (signed), as bytes to commit.
fn next_event(
    home: &Home,
    id: &Id,
    prev: Option<&AssessmentStatusEvent>,
    change: AssessmentStatusChange,
    at: u64,
) -> AssessmentStatusEvent {
    let mut e = AssessmentStatusEvent {
        v: 1,
        assessment: id.clone(),
        seq: prev.map_or(1, |p| p.seq + 1),
        prev: prev.map(|p| p.hash.clone()),
        at_ms: at,
        actor: Id::new(format!("host:{}", home.host_id)).unwrap_or_else(|_| Id::new("host").expect("valid id")),
        change,
        signatures: vec![],
        hash: Digest::of(b""),
    };
    e.hash = a::status_event_hash(&e);
    e.signatures = sign_status(home, &e.hash, id);
    e
}

/// Append one status event under the issuance lock.
fn append_status(home: &Home, id: &str, change: AssessmentStatusChange) -> Result<AssessmentStatusEvent> {
    let _l = lock(home)?;
    let row = get(home, id)?;
    let evs = events(home, &row.id)?;
    let aid = Id::new(row.id.clone())?;
    let e = next_event(home, &aid, evs.last(), change, now_ms());
    home.store.commit_records(&[], &[(NS_STATUS, &status_key(&row.id, e.seq), &e.encode())], &[])?;
    Ok(e)
}

// ------------------------------------------------------------ create

/// Create (issue) the report of a finished check, signed classically
/// (ed25519), or return the one already issued for it.
pub fn create(home: &Home, check_id: &str) -> Result<J> {
    create_with(home, check_id, &mut |_| Ok(()))
}

/// [`create`] signed under `profile`. A check that already has a report
/// returns that report, whatever profile it was signed under.
pub fn create_signed(home: &Home, check_id: &str, profile: Profile) -> Result<J> {
    create_opts(home, check_id, profile, &mut |_| Ok(()))
}

/// [`create`] with a hook called after each stage (tests interrupt it).
pub fn create_with(home: &Home, check_id: &str, hook: &mut dyn FnMut(Stage) -> Result<()>) -> Result<J> {
    create_opts(home, check_id, Profile::Classical, hook)
}

fn create_opts(home: &Home, check_id: &str, profile: Profile, hook: &mut dyn FnMut(Stage) -> Result<()>) -> Result<J> {
    let _l = lock(home)?;
    if let Some(row) = list_all(home)?.into_iter().find(|r| r.check == check_id && r.artifact == "assessment") {
        return summary(home, &row, true);
    }
    let check = jobs::get(home, check_id)?;
    if never_reached_a_tool(&check) {
        bail!(
            "This check never reached a tool call (the agent failed at start or made none), so it tried nothing and a certificate would say nothing. Fix the agent, check again, then create the certificate."
        );
    }
    let project = app::project(home, &check.project)?;
    let now = now_ms();
    // The signing keys decide the policy, which is inside the id. A hybrid report needs the
    // ML-DSA-65 key as well: made now if this computer has none, and a failure is an error (the
    // person asked for it), not a silently weaker report.
    let key = own_key(home);
    let ml = match (profile, &key) {
        (Profile::Hybrid, Ok(_)) => Some(ensure_ml_dsa_key(home)?),
        _ => None,
    };
    let (verification, issuer_keys) = match &key {
        Ok(k) => (
            AssessmentVerificationRef {
                policy: Id::new(profile.policy())?,
                required_suites: profile.suites().iter().map(|s| Id::new(*s)).collect::<Result<_, _>>()?,
                status: vec!["the issuing computer's Geometer store (geo assessment status)".into()],
            },
            std::iter::once(k.key.clone()).chain(ml.iter().map(|m| m.key.clone())).collect(),
        ),
        Err(_) => (
            AssessmentVerificationRef {
                policy: Id::new(a::POLICY_UNSIGNED)?,
                required_suites: vec![],
                status: vec!["the issuing computer's Geometer store (geo assessment status)".into()],
            },
            vec![],
        ),
    };
    let issuer = AssessmentIssuer {
        id: Id::new(format!(
            "geometer-local:{}",
            issuer_keys.first().map(|k| k.as_str()[4..20].to_string()).unwrap_or_else(|| home.host_id.clone())
        ))
        .unwrap_or_else(|_| Id::new("geometer-local").expect("valid id")),
        name: "Geometer on the computer that ran the check (self-signed; not an independent issuer)".into(),
        keys: issuer_keys,
        generator: format!("geo-host {}", env!("CARGO_PKG_VERSION")),
    };
    let mut asm = assemble::assemble(home, &check, &project, issuer, verification, now)?;
    if let Err(e) = &key {
        asm.provenance.incomplete.push(format!("Not signed: this computer's signing key is unavailable ({e})."));
        asm.manifest.notes.push(
            "Not signed: this computer's signing key was unavailable, so nothing shows who made this report.".into(),
        );
        asm.manifest.summary = a::summarize(&asm.manifest);
    }
    let m = asm.manifest;
    let aid = a::assessment_id(&m);
    let mut sa = SystemAssessment { id: aid.clone(), manifest: m, signatures: vec![] };
    if key.is_ok() {
        let suites: Vec<&str> = sa.manifest.verification.required_suites.iter().map(|s| s.as_str()).collect();
        sa.signatures = sign_assessment(home, &aid, &suites)?;
        if sa.signatures.iter().map(|s| &s.key).ne(sa.manifest.issuer.keys.iter()) {
            bail!("the signing key changed while the report was being made; try again");
        }
    }
    a::validate(&sa).map_err(|e| anyhow!("the assembled report does not validate (a Geometer bug): {e}"))?;
    hook(Stage::Assembled)?;

    // Objects first.
    let store = &home.store;
    let mut evidence: BTreeMap<String, String> = BTreeMap::new();
    for (eid, bytes, kind) in &asm.payloads {
        evidence.insert(eid.to_string(), store.publish(bytes, kind)?.to_string());
    }
    let ad = store.publish(&sa.encode(), "assessment")?;
    let pd = store.publish(&asm.provenance.encode(), "assessment_provenance")?;
    let hd = store.publish(render::html(&sa).as_bytes(), "assessment_html")?;
    let md = store.publish(render::markdown(&sa).as_bytes(), "assessment_markdown")?;
    hook(Stage::ObjectsPublished)?;

    // Then one transaction: refs, index row, issued event, supersession of the previous version.
    let subject = subject_of(&sa.manifest);
    let rs = ruleset(&sa.manifest).to_string();
    let previous: Vec<Issued> = list_all(home)?
        .into_iter()
        .filter(|r| r.project == project.id && r.subject == subject && r.ruleset == rs && r.artifact == "assessment")
        .collect();
    let version = previous.iter().map(|r| r.version).max().unwrap_or(0) + 1;
    let row = Issued {
        id: aid.to_string(),
        project: project.id.clone(),
        project_name: project.name.clone(),
        check: check.id.clone(),
        subject,
        ruleset: rs,
        version,
        issued_ms: now,
        artifact: "assessment".into(),
        derived_from: None,
        outcome: sa.manifest.summary.outcome.as_str().into(),
        signed: !sa.signatures.is_empty(),
        assessment: ad.to_string(),
        provenance: pd.to_string(),
        html: hd.to_string(),
        markdown: md.to_string(),
        evidence: evidence.clone(),
    };
    let issued = next_event(home, &aid, None, AssessmentStatusChange::Issued, now);
    let mut superseded: Vec<(String, Vec<u8>)> = vec![];
    if let Some(p) = previous.iter().max_by_key(|r| r.version) {
        let pid = Id::new(p.id.clone())?;
        let pe = events(home, &p.id)?;
        let replaced = pe.iter().any(|e| matches!(e.change, AssessmentStatusChange::Superseded { .. }));
        if !replaced {
            let e = next_event(
                home,
                &pid,
                pe.last(),
                AssessmentStatusChange::Superseded {
                    successor: aid.clone(),
                    reason: format!("a newer report (version {version}) of the same revision and rules was issued"),
                },
                now,
            );
            superseded.push((status_key(&p.id, e.seq), e.encode()));
        }
    }
    let owner = format!("assessment:{aid}");
    let mut attach: Vec<(String, String, Digest)> = vec![
        (owner.clone(), "assessment".into(), ad.clone()),
        (owner.clone(), "provenance".into(), pd),
        (owner.clone(), "html".into(), hd),
        (owner.clone(), "markdown".into(), md),
    ];
    for (eid, d) in &evidence {
        attach.push((owner.clone(), format!("evidence:{eid}"), Digest::parse(d).expect("published digest")));
    }
    let attach_refs: Vec<(&str, &str, &Digest)> = attach.iter().map(|(o, n, d)| (o.as_str(), n.as_str(), d)).collect();
    let row_bytes = serde_json::to_vec(&row)?;
    let issued_key = status_key(aid.as_str(), 1);
    let issued_bytes = issued.encode();
    let mut records: Vec<(&str, &str, &[u8])> =
        vec![(NS_INDEX, aid.as_str(), &row_bytes), (NS_STATUS, &issued_key, &issued_bytes)];
    for (k, v) in &superseded {
        records.push((NS_STATUS, k, v));
    }
    store.commit_records(&attach_refs, &records, &[])?;
    // R16: issuance is recorded in the evidence ledger, best effort.
    crate::prove::note(
        home,
        crate::prove::WORKSPACE_TENANT,
        EvidenceKind::ObservedFact,
        &format!("assessment:{aid}"),
        "AssessmentIssued",
        &json!({"assessment": aid.as_str(), "check": check.id, "outcome": row.outcome, "version": version,
            "note": "a report of a bounded check on test copies of tools; it is not evidence about production"}),
        vec![],
    );
    summary(home, &row, false)
}

// ------------------------------------------------------------ reading

/// A source of status records. Only this computer's own store is built; an
/// online lookup (a hosted status service) would implement this, keyed by
/// the assessment id alone so that no subject identity leaves the machine,
/// and it is off: nothing calls the network.
pub trait StatusSource {
    /// Plain description of where status comes from.
    fn describe(&self) -> String;
    /// The report's status, if this source has any.
    fn status(&self, id: &str) -> Result<Option<AssessmentStatusReport>>;
    /// The reader reads this source directly (its own store), so the snapshot's own time counts.
    fn direct(&self) -> bool;
}

/// This computer's store.
pub struct LocalStatus<'a>(pub &'a Home);

impl StatusSource for LocalStatus<'_> {
    fn describe(&self) -> String {
        "this computer's Geometer store".into()
    }
    fn status(&self, id: &str) -> Result<Option<AssessmentStatusReport>> {
        if get(self.0, id).is_err() {
            return Ok(None);
        }
        Ok(Some(status_report(self.0, id)?))
    }
    fn direct(&self) -> bool {
        true
    }
}

/// The report's status now: its events and a fresh statement signed by this
/// computer's key.
pub fn status_report(home: &Home, id: &str) -> Result<AssessmentStatusReport> {
    status_report_at(home, id, now_ms())
}

/// The signed status as of a given time (a fixed time makes the bytes repeatable, for a public package).
fn status_report_at(home: &Home, id: &str, now: u64) -> Result<AssessmentStatusReport> {
    let evs = events(home, id)?;
    let aid = Id::new(id)?;
    let mut st = AssessmentStatusStatement {
        v: 1,
        assessment: aid.clone(),
        as_of_ms: now,
        events: evs.len() as u64,
        head: evs.last().map(|e| e.hash.clone()),
        signatures: vec![],
    };
    let h = a::statement_hash(&st);
    st.signatures = sign_status(home, &h, &aid);
    Ok(AssessmentStatusReport {
        snapshot: AssessmentStatusSnapshot {
            assessment: aid,
            as_of_ms: now,
            source: "the issuing computer's Geometer store".into(),
            events: evs,
        },
        statement: Some(st),
    })
}

/// The project's current revision, for "does it still apply?" (read only).
fn current_revision(home: &Home, project: &str) -> Option<Digest> {
    let p = app::project(home, project).ok()?;
    let root = app::live_root(&p).ok()?;
    let g = geo_discover::discover(&root, &Default::default()).ok()?;
    Some(g.revision.digest)
}

fn evidence_bytes(
    home: &Home,
    row: &Issued,
) -> BTreeMap<String, (Option<Vec<u8>>, AssessmentPayloadAvailability, String)> {
    let forgotten: BTreeMap<String, J> = home
        .store
        .list_kv(NS_FORGOTTEN)
        .unwrap_or_default()
        .into_iter()
        .filter_map(|(k, b)| {
            k.strip_prefix(&format!("{}/", row.id))
                .map(|e| (e.to_string(), serde_json::from_slice(&b).unwrap_or(J::Null)))
        })
        .collect();
    row.evidence
        .iter()
        .map(|(eid, d)| {
            if let Some(f) = forgotten.get(eid) {
                return (
                    eid.clone(),
                    (
                        None,
                        AssessmentPayloadAvailability::Deleted,
                        format!(
                            "removed on {}: {}",
                            geo_verify::assessment::fmt_utc(f["ms"].as_u64().unwrap_or(0)),
                            f["reason"].as_str().unwrap_or("")
                        ),
                    ),
                );
            }
            match Digest::parse(d).map(|d| home.store.read(&d)) {
                Some(Ok(b)) => (eid.clone(), (Some(b), AssessmentPayloadAvailability::Included, String::new())),
                _ => (
                    eid.clone(),
                    (
                        None,
                        AssessmentPayloadAvailability::NotRetained,
                        "no longer in this computer's store (removed or damaged)".into(),
                    ),
                ),
            }
        })
        .collect()
}

/// Verify a stored report here: this computer's key (trusted because it is
/// this computer's, which is self-signed trust), its key log, status read
/// directly from the store, the evidence in the store and, when the project
/// is still open, its current revision.
pub fn verify_here(home: &Home, row: &Issued) -> Result<AssessmentVerification> {
    verify_here_with(home, row, current_revision(home, &row.project))
}

/// [`verify_here`] with the project's current revision already known (a list reads it once).
fn verify_here_with(home: &Home, row: &Issued, current: Option<Digest>) -> Result<AssessmentVerification> {
    let sa = assessment(home, row)?;
    let mut files: BTreeMap<String, Option<Vec<u8>>> = BTreeMap::new();
    let mut entries = vec![];
    let avail = evidence_bytes(home, row);
    for e in &sa.manifest.evidence {
        let p = render::evidence_path(e);
        let (bytes, av, reason) = avail.get(e.id.as_str()).cloned().unwrap_or((
            None,
            AssessmentPayloadAvailability::NotRetained,
            "not kept".into(),
        ));
        entries.push(AssessmentBundleFile {
            evidence: e.id.clone(),
            availability: av,
            path: (av == AssessmentPayloadAvailability::Included).then(|| p.clone()),
            digest: bytes.as_ref().map(|b| Digest::of(b)),
            size: bytes.as_ref().map(|b| b.len() as u64),
            reason,
        });
        if let Some(b) = bytes {
            files.insert(p, Some(b));
        }
    }
    let bundle = bundle_of(home, &sa, entries, None, vec![], vec![])?;
    let keys = own_keys(home);
    let policy = AssessmentTrustPolicy {
        id: Id::new("this-computer")?,
        keys,
        key_log: own_key_log(home).unwrap_or_default(),
        key_log_as_of_ms: Some(now_ms()),
        max_status_age_ms: Some(geo_verify::assessment::DEFAULT_MAX_STATUS_AGE_MS),
    };
    let src = LocalStatus(home);
    let status = src.status(&row.id)?.map(|r| geo_verify::assessment::StatusInput {
        report: r,
        source: src.describe(),
        direct: src.direct(),
    });
    let expected = current.map(|d| Expected { revision: Some(d), ..Default::default() });
    let pack = host_pack(home);
    let packs: Vec<EvidencePack> = pack.into_iter().collect();
    Ok(geo_verify::assessment::verify(&geo_verify::assessment::Inputs {
        bundle: &bundle,
        files: &files,
        policy: &policy,
        status: status.as_ref(),
        anchors: &[],
        packs: &packs,
        expected: expected.as_ref(),
        now_ms: now_ms(),
    }))
}

fn host_pack(home: &Home) -> Option<EvidencePack> {
    let l = geo_evidence::Ledger::open(&crate::prove::host_root(home)).ok()?;
    geo_evidence::export::pack(
        &l,
        &geo_evidence::Access::Tenant(crate::prove::WORKSPACE_TENANT.into()),
        crate::prove::WORKSPACE_TENANT,
        &Default::default(),
    )
    .ok()
}

fn bundle_of(
    home: &Home,
    sa: &SystemAssessment,
    files: Vec<AssessmentBundleFile>,
    status: Option<AssessmentStatusReport>,
    renewals: Vec<AssessmentRenewal>,
    notes: Vec<String>,
) -> Result<AssessmentBundle> {
    let row = get(home, sa.id.as_str()).ok();
    let provenance = row
        .as_ref()
        .and_then(|r| Digest::parse(&r.provenance))
        .and_then(|d| home.store.read(&d).ok())
        .and_then(|b| AssessmentProvenance::decode(&b).ok());
    Ok(AssessmentBundle {
        format: a::BUNDLE_FORMAT.into(),
        v: a::BUNDLE_VERSION,
        assessment: sa.clone(),
        files,
        status: status.as_ref().map(|s| s.snapshot.clone()),
        statement: status.and_then(|s| s.statement),
        renewals,
        key_hints: own_keys(home),
        key_log: own_key_log(home).unwrap_or_default(),
        provenance,
        exported_ms: now_ms(),
        notes,
    })
}

fn axes_words(v: &AssessmentVerification) -> J {
    let integrity = match v.standing.integrity {
        AssessmentIntegrity::VerifiedAgainstTrustedInputs => {
            "Yes. It matches its signature from this computer's own key (self-signed, not checked by anyone else)."
        }
        AssessmentIntegrity::Unsigned => "Not signed, so this cannot be shown.",
        AssessmentIntegrity::Unverifiable => "Cannot be shown: it is not signed by a key you trust.",
        AssessmentIntegrity::Invalid => "No. Something in it changed after it was signed, or a signature is wrong.",
    };
    let applicability = match v.standing.applicability {
        AssessmentApplicability::CurrentForDeclaredSubject => {
            "Yes, as far as this computer knows: nothing has replaced or withdrawn it."
        }
        AssessmentApplicability::Superseded => "No. A newer report of the same code and rules replaced it.",
        AssessmentApplicability::Invalidated => "No. The code, settings or rules have changed since it was made.",
        AssessmentApplicability::Withdrawn => "No. It was withdrawn.",
        AssessmentApplicability::Expired => "No. It is past its expiry.",
        AssessmentApplicability::StatusUnknown => "Unknown: there is no recent status to say.",
    };
    json!({"integrity": v.standing.integrity.as_str(), "integrity_words": integrity,
        "applicability": v.standing.applicability.as_str(), "applicability_words": applicability})
}

fn summary(home: &Home, row: &Issued, existing: bool) -> Result<J> {
    summary_with(home, row, existing, current_revision(home, &row.project))
}

fn summary_with(home: &Home, row: &Issued, existing: bool, current: Option<Digest>) -> Result<J> {
    let sa = assessment(home, row)?;
    let m = &sa.manifest;
    let v = verify_here_with(home, row, current).ok();
    let evs = events(home, &row.id).unwrap_or_default();
    let mut out = json!({
        "id": row.id,
        // Four words and a number made from the report's id, for two people to compare aloud (ADR-0048).
        "fingerprint": crate::certificate::fingerprint_of(&row.id),
        "existing": existing,
        "project": row.project,
        "project_name": row.project_name,
        "check": row.check,
        "version": row.version,
        "issued_ms": row.issued_ms,
        "artifact": row.artifact,
        "derived_from": row.derived_from,
        "signed": row.signed,
        "signature_suites": sa.signatures.iter().map(|s| s.suite.as_str()).collect::<Vec<_>>(),
        "subject": row.subject,
        "status": evs.iter().map(|e| json!({"seq": e.seq, "at_ms": e.at_ms, "change": serde_json::from_slice::<J>(&e.change.encode()).unwrap_or(J::Null)})).collect::<Vec<_>>(),
        "axes": v.as_ref().map(axes_words),
        "verification": v.as_ref().map(|v| serde_json::from_slice::<J>(&v.encode()).unwrap_or(J::Null)),
    });
    if let (Some(o), J::Object(mv)) = (out.as_object_mut(), manifest_view(m)) {
        o.extend(mv);
    }
    Ok(out)
}

/// What a manifest says, for people: its outcome, the claim, one entry per rule and the limits. Shared by an
/// issued report's view and the unsigned draft, so the two read the same way.
pub(crate) fn manifest_view(m: &AssessmentManifest) -> J {
    json!({
        "outcome": m.summary.outcome.as_str(),
        "outcome_words": render::outcome_words(m.summary.outcome),
        "headline": m.claim.statement,
        "rules": m.findings.iter().map(|f| {
            let r = m.rules.iter().find(|r| r.rule.id == f.rule);
            json!({"rule": f.rule.as_str(), "statement": r.map(|r| r.statement.clone()), "required": r.map(|r| r.required),
                "outcome": f.outcome.as_str(), "outcome_words": render::outcome_words(f.outcome), "detail": f.statement,
                "unknowns": f.unknowns, "exclusions": f.exclusions, "assumptions": f.assumptions,
                "witnesses": f.witnesses.iter().map(|w| w.as_str()).collect::<Vec<_>>()})
        }).collect::<Vec<_>>(),
        "limits": {
            "not_reached": m.methods.iter().flat_map(|x| x.unexercised_paths.clone()).collect::<Vec<_>>(),
            "rules_not_reached": m.methods.iter().flat_map(|x| x.unexercised_rules.iter().map(|r| r.to_string())).collect::<Vec<_>>(),
            "conditions": m.claim.conditions,
            "outside": m.subject.boundary.outside,
            "unknown_required": m.summary.incomplete_required.iter().map(|x| x.as_str()).collect::<Vec<_>>(),
            "missing_evidence": m.summary.missing_evidence.iter().map(|x| x.as_str()).collect::<Vec<_>>(),
            "notes": crate::checklist::other_notes(&m.notes),
        },
        "checklist": crate::checklist::from_notes(&m.notes),
    })
}

/// The latest finished check of a project that searched its agent's tasks and has a stored explore report.
pub fn latest_finished_check(home: &Home, project: &str) -> Result<Option<jobs::Check>> {
    Ok(jobs::list(home)?
        .into_iter()
        .filter(|c| c.project == project && c.state.terminal())
        .filter(|c| c.steps.iter().any(|s| s.kind == jobs::StepKind::Explore && s.report.is_some()))
        .max_by_key(|c| c.finished_ms.unwrap_or(c.created_ms)))
}

/// The certificate draft (ADR-0048, plan 6.9): what a report would say if issued now, built from the latest finished
/// check. It is **not** signed, not stored, not entered in the evidence ledger and has no id or fingerprint: nothing
/// in the store changes, so it cannot be mistaken for, or exported as, a certificate.
pub fn draft(home: &Home, project_id: &str) -> Result<J> {
    let project = app::project(home, project_id)?;
    let Some(check) = latest_finished_check(home, project_id)? else {
        bail!(
            "no check has finished yet for this project, so there is nothing to draft a certificate from. Run Check this project first."
        );
    };
    let now = now_ms();
    let issuer = AssessmentIssuer {
        id: Id::new("geometer-local:draft")?,
        name: "Draft: not signed and not issued".into(),
        keys: vec![],
        generator: format!("geo-host {}", env!("CARGO_PKG_VERSION")),
    };
    let verification =
        AssessmentVerificationRef { policy: Id::new(a::POLICY_UNSIGNED)?, required_suites: vec![], status: vec![] };
    let asm = assemble::assemble(home, &check, &project, issuer, verification, now)?;
    let m = asm.manifest;
    let mut v = manifest_view(&m);
    let o = v.as_object_mut().expect("an object");
    o.insert("draft".into(), json!(true));
    o.insert("signed".into(), json!(false));
    o.insert("project".into(), json!(project.id));
    o.insert("project_name".into(), json!(project.name));
    o.insert("check".into(), json!(check.id));
    o.insert("generated_ms".into(), json!(now));
    o.insert("subject".into(), json!(subject_of(&m)));
    o.insert(
        "words".into(),
        json!("Draft, not signed. This is what a certificate would say if it were issued now. It is not a certificate: it has no signature, no fingerprint and cannot be exported or verified."),
    );
    Ok(v)
}

/// A check whose agent never started or whose runs reached no tool call: no certificate is offered from it.
pub(crate) fn never_reached_a_tool(c: &jobs::Check) -> bool {
    c.outcome.as_ref().is_some_and(|o| !o["agent_not_run"].is_null())
}

/// Reports of one project (newest first), each with the three axes judged here.
pub fn list(home: &Home, project: &str) -> Result<J> {
    let rows: Vec<Issued> = list_all(home)?.into_iter().filter(|r| r.project == project).collect();
    let current = current_revision(home, project);
    let mut out = vec![];
    for r in &rows {
        out.push(
            summary_with(home, r, true, current.clone())
                .unwrap_or_else(|e| json!({"id": r.id, "error": format!("{e:#}")})),
        );
    }
    // Finished checks a report can be created from.
    let made: std::collections::BTreeSet<String> = rows.iter().map(|r| r.check.clone()).collect();
    let checks: Vec<J> = jobs::list(home)?
        .into_iter()
        .filter(|c| c.project == project && c.state.terminal())
        .filter(|c| c.steps.iter().any(|s| s.kind == jobs::StepKind::Explore && s.report.is_some()))
        .filter(|c| !never_reached_a_tool(c))
        .map(|c| json!({"id": c.id, "state": c.state.as_str(), "finished_ms": c.finished_ms, "has_report": made.contains(&c.id),
            "headline": c.outcome.as_ref().map(|o| o["kind"].clone())}))
        .collect();
    Ok(json!({"reports": out, "checks": checks}))
}

pub fn view(home: &Home, id: &str) -> Result<J> {
    summary(home, &get(home, id)?, true)
}

/// The stored explanation page (`html` or `markdown`), byte for byte as rendered at issuance.
pub fn page(home: &Home, id: &str, kind: &str) -> Result<Vec<u8>> {
    let row = get(home, id)?;
    let d = Digest::parse(if kind == "html" { &row.html } else { &row.markdown }).context("stored digest")?;
    Ok(home.store.read(&d)?)
}

// ------------------------------------------------------------ export

#[derive(Debug, Clone, Default)]
pub struct ExportOptions {
    /// Include private evidence (the owner's decision; secrets are still withheld).
    pub include_private: bool,
    /// Export a separately identified redacted copy for sharing instead.
    pub public: bool,
}

/// The bundle's file list, the files to write (path, bytes), and the included and withheld counts.
type SelectedEvidence = (Vec<AssessmentBundleFile>, Vec<(String, Vec<u8>)>, usize, usize);

/// Which evidence may leave the computer, and why the rest may not: the bundle's file list, the files to write
/// (path, bytes), and the counts. Shared by the folder export and the public package.
fn select_evidence(home: &Home, row: &Issued, sa: &SystemAssessment, include_private: bool) -> SelectedEvidence {
    let extra = secrets::known_values();
    let avail = evidence_bytes(home, row);
    let mut files = vec![];
    let mut written = vec![];
    let mut included = 0;
    let mut withheld = 0;
    for e in &sa.manifest.evidence {
        let p = render::evidence_path(e);
        let (bytes, mut av, mut reason) = avail.get(e.id.as_str()).cloned().unwrap_or((
            None,
            AssessmentPayloadAvailability::NotRetained,
            "not kept".into(),
        ));
        let mut write: Option<Vec<u8>> = None;
        if let Some(b) = bytes {
            if e.payload != PayloadState::Present {
                av = AssessmentPayloadAvailability::Redacted;
                reason = "only a redacted view exists".into();
            } else if e.privacy == AssessmentEvidencePrivacy::Private && !include_private {
                av = AssessmentPayloadAvailability::WithheldPrivate;
                reason = "private: it stays on this computer unless its owner exports it on purpose".into();
            } else if let Some(what) = secrets::detect(&b, &extra) {
                av = AssessmentPayloadAvailability::WithheldSecret;
                reason = format!("withheld: it contains text that looks like {what}");
            } else {
                write = Some(b);
            }
        }
        files.push(AssessmentBundleFile {
            evidence: e.id.clone(),
            availability: av,
            path: write.as_ref().map(|_| p.clone()),
            digest: write.as_ref().map(|b| Digest::of(b)),
            size: write.as_ref().map(|b| b.len() as u64),
            reason,
        });
        if let Some(b) = write {
            written.push((p, b));
            included += 1;
        } else {
            withheld += 1;
        }
    }
    (files, written, included, withheld)
}

/// Export a report as a self-contained folder. Returns where and what.
pub fn export(home: &Home, id: &str, out: Option<&Path>, o: &ExportOptions) -> Result<J> {
    let mut row = get(home, id)?;
    if o.public && row.artifact == "assessment" {
        row = redacted_copy(home, &row)?;
    }
    let sa = assessment(home, &row)?;
    let dir = out
        .map(Path::to_path_buf)
        .unwrap_or_else(|| home.dir.join("exports").join(format!("assessment-{}-{}", &row.id[11..23], now_ms())));
    std::fs::create_dir_all(dir.join("evidence"))?;
    let (files, written, included, withheld) = select_evidence(home, &row, &sa, o.include_private);
    for (p, b) in written {
        std::fs::write(dir.join(&p), b)?;
    }
    let status = status_report(home, &row.id)?;
    let renewals = renewals(home, &row.id)?;
    let notes = vec![
        "Made on this computer by Geometer. The issuer is self-signed: its key is this computer's own, not an independently trusted issuer.".to_string(),
        "The key and key log in this folder are hints. Get the issuer's key from the issuer directly before trusting it.".into(),
        "Evidence that is not included is listed with the reason. The report still cites its digest.".into(),
        "Text that looked like a secret was removed before signing, and files that look like they contain one are withheld. This is pattern matching, not complete.".into(),
    ];
    let bundle = bundle_of(home, &sa, files, Some(status.clone()), renewals, notes)?;
    std::fs::write(dir.join("bundle.json"), bundle.encode())?;
    std::fs::write(dir.join("assessment.json"), sa.encode())?;
    std::fs::write(dir.join("report.html"), page(home, &row.id, "html")?)?;
    std::fs::write(dir.join("report.md"), page(home, &row.id, "markdown")?)?;
    // The page to open first: the three gauges apart, scope, findings, what was not checked, limits and how to
    // verify. Static, escaped, script-free and offline (ADR-0048, plan 6.9).
    std::fs::write(dir.join("index.html"), crate::certificate::index_html(&summary(home, &row, true)?, now_ms()))?;
    std::fs::write(dir.join("status.json"), status.encode())?;
    if let Ok(k) = own_key(home) {
        std::fs::write(dir.join("issuer-key.json"), k.encode())?;
    }
    // A hybrid report also needs the ML-DSA-65 key to be checked without the key log.
    if sa.manifest.verification.required_suites.iter().any(|s| s.as_str() == geo_verify::suite::ML_DSA_65)
        && let Ok(Some(k)) = own_ml_dsa_key(home)
    {
        std::fs::write(dir.join("issuer-key-ml-dsa-65.json"), k.encode())?;
    }
    let log: Vec<u8> =
        own_key_log(home).unwrap_or_default().iter().flat_map(|e| [e.encode(), b"\n".to_vec()].concat()).collect();
    std::fs::write(dir.join("issuer-key-log.jsonl"), log)?;
    if o.include_private
        && let Some(p) = host_pack(home)
    {
        std::fs::create_dir_all(dir.join("ledger"))?;
        std::fs::write(dir.join("ledger").join("evidence-workspace.json"), p.encode())?;
    }
    std::fs::write(
        dir.join("README.txt"),
        format!(
            "Assessment report {id}\n\nindex.html               open this first: the three gauges apart, scope, findings, what was not checked, limits, how to verify (no script, works offline)\nreport.html / report.md  the full report, readable without Geometer or a network\nbundle.json              the report, its evidence list and its status, for a verifier\nassessment.json          the report alone (manifest and signatures)\nevidence/                the evidence files that were allowed to leave the computer ({included} included, {withheld} not)\nstatus.json              the report's status as of this export, signed\nissuer-key.json          the issuer's public key (a hint: get it from the issuer directly before trusting it)\nissuer-key-log.jsonl     the issuer's key log (rotation and revocation)\nissuer-key-ml-dsa-65.json  for a hybrid report only: the issuer's ML-DSA-65 public key (a hint, as above)\n\nTo check it without Geometer installed:\n\n  geo-verify assessment . --trust-key <the issuer's key file> --key-log <the issuer's key log>\n\nAdd --require-profile hybrid to accept it only if it carries both an ed25519 and an ML-DSA-65 signature.\n\nIt shows whether the report is unchanged since it was signed, who signed it, which evidence is included and\nmatches, and whether recent status says it still applies. It does not rerun the check or show that what it\nfound is true.\n",
            id = row.id
        ),
    )?;
    // A copy made for sharing is the publishing step: it is recorded as the person's publish_assessment
    // decision (M4, crate::decisions), the one record of that decision. Nothing is sent anywhere.
    let decision = if o.public && row.artifact == "redacted_derivative" {
        let original = row.derived_from.clone().unwrap_or_default();
        crate::decisions::record(
            home,
            Some(&row.project),
            LifecycleKind::PublishAssessment,
            &crate::rules::default_reviewer(),
            &original,
            None,
            crate::decisions::args(&[
                ("assessment", original.as_str()),
                ("redacted_copy", row.id.as_str()),
                ("folder", &dir.to_string_lossy()),
            ]),
            vec![row.id.clone()],
            None,
            None,
            "a redacted copy for sharing was exported to a folder on this computer; nothing was published online",
        )
        .ok()
        .map(|d| d.id.to_string())
    } else {
        None
    };
    Ok(json!({
        "decision": decision,
        "id": row.id, "dir": dir.to_string_lossy(), "artifact": row.artifact, "derived_from": row.derived_from,
        "included": included, "withheld": withheld,
        "headline": format!("Saved the report to {}. {included} evidence file(s) are included and {withheld} are not (each is listed with the reason). Nothing was added to your project.", dir.display()),
    }))
}

/// The redacted public copy of a report: a new assessment (artifact
/// `redacted_derivative`, its own id, `derived_from` the original) with every
/// private evidence payload marked redacted. Created once per original.
fn redacted_copy(home: &Home, original: &Issued) -> Result<Issued> {
    let _l = lock(home)?;
    if let Some(r) = list_all(home)?.into_iter().find(|r| r.derived_from.as_deref() == Some(original.id.as_str())) {
        return Ok(r);
    }
    let sa = assessment(home, original)?;
    let mut m = sa.manifest.clone();
    m.artifact = AssessmentArtifactKind::RedactedDerivative;
    m.derived_from = Some(sa.id.clone());
    m.issued_ms = now_ms().max(m.issued_ms);
    let mut redacted = 0;
    for e in &mut m.evidence {
        if e.privacy == AssessmentEvidencePrivacy::Private {
            e.payload = PayloadState::Redacted;
            e.redactions = vec!["the payload is private to the issuer; only its digest is published".into()];
            e.location = None;
            redacted += 1;
        }
    }
    m.notes.push(format!(
        "A redacted copy for sharing: {redacted} private evidence payload(s) are withheld and only their digests are published. The original report ({}) is unchanged.",
        sa.id
    ));
    m.summary = a::summarize(&m);
    let aid = a::assessment_id(&m);
    let mut out = SystemAssessment { id: aid.clone(), manifest: m, signatures: vec![] };
    // Signed under the same suites as the original (a hybrid original gives a hybrid copy).
    let suites: Vec<String> = out.manifest.verification.required_suites.iter().map(|s| s.to_string()).collect();
    out.signatures = sign_assessment(home, &aid, &suites.iter().map(String::as_str).collect::<Vec<_>>())?;
    a::validate(&out).map_err(|e| anyhow!("the redacted copy does not validate (a Geometer bug): {e}"))?;
    let store = &home.store;
    let ad = store.publish(&out.encode(), "assessment")?;
    let hd = store.publish(render::html(&out).as_bytes(), "assessment_html")?;
    let md = store.publish(render::markdown(&out).as_bytes(), "assessment_markdown")?;
    let row = Issued {
        id: aid.to_string(),
        artifact: "redacted_derivative".into(),
        derived_from: Some(original.id.clone()),
        issued_ms: out.manifest.issued_ms,
        outcome: out.manifest.summary.outcome.as_str().into(),
        assessment: ad.to_string(),
        html: hd.to_string(),
        markdown: md.to_string(),
        signed: !out.signatures.is_empty(),
        ..original.clone()
    };
    let issued = next_event(home, &aid, None, AssessmentStatusChange::Issued, row.issued_ms);
    let owner = format!("assessment:{aid}");
    let mut attach: Vec<(String, String, Digest)> = vec![
        (owner.clone(), "assessment".into(), ad),
        (owner.clone(), "html".into(), hd),
        (owner.clone(), "markdown".into(), md),
    ];
    for (eid, d) in &row.evidence {
        attach.push((owner.clone(), format!("evidence:{eid}"), Digest::parse(d).expect("stored digest")));
    }
    let refs: Vec<(&str, &str, &Digest)> = attach.iter().map(|(o, n, d)| (o.as_str(), n.as_str(), d)).collect();
    let rb = serde_json::to_vec(&row)?;
    let ik = status_key(aid.as_str(), 1);
    let ib = issued.encode();
    store.commit_records(&refs, &[(NS_INDEX, aid.as_str(), &rb), (NS_STATUS, &ik, &ib)], &[])?;
    Ok(row)
}

// ------------------------------------------------------------ the public package (certificate links)

/// What a published certificate link holds: the redacted public copy of a report and the files that may leave the
/// computer, built the same way every time so the preview and the upload are the same bytes.
pub struct PublicPackage {
    /// The redacted public copy's row (its own id, derived from the original).
    pub row: Issued,
    /// Path to bytes: `bundle.json`, `status.json`, `issuer-key-log.jsonl` and `evidence/...`.
    pub files: BTreeMap<String, Vec<u8>>,
    /// Evidence files kept on this computer (private, secret-looking, redacted or not retained).
    pub withheld: usize,
    /// The issuer key that signed the copy (the key that proves ownership of the link).
    pub key: AssessmentTrustedKey,
}

/// Build the public package of a report. Nothing is written outside this computer's store (the redacted copy is
/// made once, as `export --public` does), and nothing is sent. Repeatable: no clock, no host name, no path and no
/// project id goes in. The key label is replaced by a neutral one, the provenance record is left out.
pub fn public_package(home: &Home, id: &str) -> Result<PublicPackage> {
    let mut row = get(home, id)?;
    if row.artifact == "assessment" {
        row = redacted_copy(home, &row)?;
    }
    let sa = assessment(home, &row)?;
    let (files, written, _included, withheld) = select_evidence(home, &row, &sa, false);
    let last = events(home, &row.id)?.last().map(|e| e.at_ms).unwrap_or(row.issued_ms);
    let status = status_report_at(home, &row.id, last)?;
    let mut key = own_key(home)?;
    key.label = "the issuer's key".into();
    let hints: Vec<AssessmentTrustedKey> = own_keys(home)
        .into_iter()
        .map(|mut k| {
            k.label = "the issuer's key".into();
            k
        })
        .collect();
    let notes = vec![
        "Published by the issuer. The issuer is self-signed: its key is the issuer's own, not an independently trusted issuer.".to_string(),
        "The key and key log here are hints. Get the issuer's key from the issuer directly before trusting it.".into(),
        "Evidence that is not included is listed with the reason. The report still cites its digest.".into(),
    ];
    let mut bundle = bundle_of(home, &sa, files, Some(status.clone()), renewals(home, &row.id)?, notes)?;
    bundle.provenance = None;
    bundle.key_hints = hints;
    bundle.exported_ms = row.issued_ms;
    let mut out: BTreeMap<String, Vec<u8>> = BTreeMap::new();
    out.insert("bundle.json".into(), bundle.encode());
    out.insert("status.json".into(), status.encode());
    let log: Vec<u8> =
        own_key_log(home).unwrap_or_default().iter().flat_map(|e| [e.encode(), b"\n".to_vec()].concat()).collect();
    out.insert("issuer-key-log.jsonl".into(), log);
    for (p, b) in written {
        out.insert(p, b);
    }
    Ok(PublicPackage { row, files: out, withheld, key })
}

/// Sign `message` with the key that signed the report (the link's ownership key). Fails when that key is not
/// this computer's current one.
pub fn sign_for_link(home: &Home, message: &[u8]) -> Result<(Id, Vec<u8>)> {
    sign_bytes(home, message)
}

/// A readable summary of a package for the preview: the report's title-equivalent words, rules, code version.
pub fn public_summary(home: &Home, row: &Issued) -> Result<J> {
    let sa = assessment(home, row)?;
    let mut v = manifest_view(&sa.manifest);
    if let J::Object(o) = &mut v {
        o.insert("subject".into(), J::String(row.subject.clone()));
    }
    Ok(v)
}

// ------------------------------------------------------------ verify a file

/// Which key the person trusts when checking a report file.
#[derive(Debug, Clone)]
pub enum Trust {
    /// This computer's own key (self-signed trust).
    ThisComputer,
    /// A key file the person chose.
    Key(AssessmentTrustedKey),
    /// No key: shows what can be checked without one.
    None,
}

/// Check a report file (a bundle, a bundle folder or a bare assessment) with
/// the key the person chose. Keys inside the file are never trusted.
pub fn verify_file(home: &Home, path: &Path, trust: Trust, anchors: &[PathBuf]) -> Result<J> {
    let (dir, file) = if path.is_dir() {
        (path.to_path_buf(), path.join("bundle.json"))
    } else {
        (path.parent().map(Path::to_path_buf).unwrap_or_default(), path.to_path_buf())
    };
    let bytes = std::fs::read(&file).with_context(|| file.display().to_string())?;
    verify_bytes(home, &bytes, Some(&dir), trust, anchors)
}

/// [`verify_file`] from bytes (the workspace's upload); `dir` is where
/// evidence files are looked for (none for an upload).
pub fn verify_bytes(home: &Home, bytes: &[u8], dir: Option<&Path>, trust: Trust, anchors: &[PathBuf]) -> Result<J> {
    let bundle = geo_verify::assessment::read_bundle(bytes)
        .map_err(|e| anyhow!("This is not a report Geometer can read: {e}"))?;
    let mut files: BTreeMap<String, Option<Vec<u8>>> = BTreeMap::new();
    if let Some(d) = dir {
        for f in &bundle.files {
            if let Some(p) = &f.path {
                let b = geo_verify::assessment::safe_path(p).then(|| std::fs::read(d.join(p)).ok()).flatten();
                files.insert(p.clone(), b);
            }
        }
    }
    let (keys, log, label) = match trust {
        Trust::ThisComputer => (own_keys(home), own_key_log(home).unwrap_or_default(), "this computer's own key"),
        Trust::Key(k) => (vec![k], vec![], "the key file you chose"),
        Trust::None => (vec![], vec![], "no key"),
    };
    let policy = AssessmentTrustPolicy {
        id: Id::new("chosen")?,
        keys,
        key_log_as_of_ms: (!log.is_empty()).then(now_ms),
        key_log: log,
        max_status_age_ms: Some(geo_verify::assessment::DEFAULT_MAX_STATUS_AGE_MS),
    };
    // Status: this computer's store when it issued the report; otherwise only what the file carries.
    let local = LocalStatus(home);
    let status = local.status(bundle.assessment.id.as_str())?.map(|r| geo_verify::assessment::StatusInput {
        report: r,
        source: local.describe(),
        direct: true,
    });
    let anchors: Vec<Anchor> = anchors
        .iter()
        .map(|p| Anchor::decode(&std::fs::read(p)?).map_err(|e| anyhow!("{}: not an anchor file: {e}", p.display())))
        .collect::<Result<_>>()?;
    let v = geo_verify::assessment::verify(&geo_verify::assessment::Inputs {
        bundle: &bundle,
        files: &files,
        policy: &policy,
        status: status.as_ref(),
        anchors: &anchors,
        packs: &[],
        expected: None,
        now_ms: now_ms(),
    });
    let mut j: J = serde_json::from_slice(&v.encode())?;
    j["axes"] = axes_words(&v);
    if !matches!(v.standing.integrity, AssessmentIntegrity::VerifiedAgainstTrustedInputs) {
        j["axes"]["integrity_words"] = json!(match v.standing.integrity {
            AssessmentIntegrity::Invalid => "No. Something in it changed after it was signed, or a signature is wrong.",
            AssessmentIntegrity::Unsigned => "Not signed, so this cannot be shown.",
            _ => "Cannot be shown: it is not signed by the key you chose to trust.",
        });
    } else {
        j["axes"]["integrity_words"] = json!(format!("Yes. It matches its signature from {label}."));
    }
    j["text"] = json!(geo_verify::assessment::text(&v));
    j["exit_code"] = json!(geo_verify::assessment::exit_code(&v));
    j["outcome_words"] = json!(render::outcome_words(v.standing.outcome));
    j["name"] = json!(bundle.assessment.manifest.subject.name);
    j["trusted_with"] = json!(label);
    Ok(j)
}

// ------------------------------------------------------------ lifecycle

/// Withdraw a report: the issuer no longer stands behind it. Its results stay as they were.
pub fn withdraw(home: &Home, id: &str, reason: &str) -> Result<J> {
    let e = append_status(home, id, AssessmentStatusChange::Withdrawn { reason: reason.into() })?;
    Ok(
        json!({"id": id, "seq": e.seq, "headline": "Withdrawn. The report and its results are kept as they were; anyone checking it with recent status sees that it was withdrawn."}),
    )
}

/// Mark a report as no longer applying because of the named changes.
pub fn invalidate(home: &Home, id: &str, triggers: Vec<AssessmentInvalidation>, reason: &str) -> Result<J> {
    if triggers.is_empty() {
        bail!("say what changed (for example config_changed)");
    }
    let e = append_status(home, id, AssessmentStatusChange::Invalidated { triggers, reason: reason.into() })?;
    Ok(json!({"id": id, "seq": e.seq, "headline": "Marked as no longer applying. Its results are not changed."}))
}

/// Remove one evidence payload of a report. The report keeps citing its
/// digest; exports and checks show it as deleted, and deleting required
/// evidence marks the report as no longer applying.
pub fn forget_evidence(home: &Home, id: &str, evidence: &str, reason: &str) -> Result<J> {
    let row = get(home, id)?;
    let sa = assessment(home, &row)?;
    let item = sa
        .manifest
        .evidence
        .iter()
        .find(|e| e.id.as_str() == evidence)
        .with_context(|| format!("no evidence {evidence} in report {id}"))?;
    let d = row.evidence.get(evidence).and_then(|d| Digest::parse(d)).context("no stored payload")?;
    let key = format!("{id}/{evidence}");
    let rec = serde_json::to_vec(&json!({"ms": now_ms(), "reason": reason}))?;
    home.store.commit_records(&[], &[(NS_FORGOTTEN, &key, &rec)], &[NS_FORGOTTEN])?;
    home.store.detach(&format!("assessment:{id}"), &format!("evidence:{evidence}"))?;
    // Remove the bytes only when nothing else names them.
    let still = home.store.referrers(&d)?.into_iter().any(|r| !matches!(r, geo_artifacts::Referrer::Record { .. }));
    let mut removed = false;
    if !still {
        home.store.remove_objects(&[d.to_string()])?;
        removed = true;
    }
    if item.required {
        append_status(
            home,
            id,
            AssessmentStatusChange::Invalidated {
                triggers: vec![AssessmentInvalidation::EvidenceDeleted],
                reason: format!("required evidence {evidence} was removed: {reason}"),
            },
        )?;
    }
    Ok(json!({"id": id, "evidence": evidence, "required": item.required, "bytes_removed": removed,
    "headline": if item.required {
        "Removed. The report still lists it, marked as deleted, and is now marked as no longer applying because it depended on it."
    } else {
        "Removed. The report still lists it, marked as deleted."
    }}))
}

fn renewals(home: &Home, id: &str) -> Result<Vec<AssessmentRenewal>> {
    let prefix = format!("{id}/");
    let mut v: Vec<(String, AssessmentRenewal)> = home
        .store
        .list_kv(NS_RENEWALS)?
        .into_iter()
        .filter(|(k, _)| k.starts_with(&prefix))
        .filter_map(|(k, b)| AssessmentRenewal::decode(&b).ok().map(|r| (k, r)))
        .collect();
    v.sort_by(|a, b| a.0.cmp(&b.0));
    Ok(v.into_iter().map(|(_, r)| r).collect())
}

/// Preservation renewal: verify the report now, keep that result, a fresh
/// signed status statement and an anchor of the evidence ledger, and record a
/// signed renewal linking them to the report and its evidence digests.
/// Refused when the report does not verify now: renewal cannot restore trust
/// in a record that is already untrusted, and it never proves when the
/// original was signed.
pub fn renew(home: &Home, id: &str) -> Result<J> {
    let row = get(home, id)?;
    let sa = assessment(home, &row)?;
    let v = verify_here(home, &row)?;
    if v.standing.integrity != AssessmentIntegrity::VerifiedAgainstTrustedInputs {
        bail!(
            "This report does not verify now ({}), so it cannot be renewed: renewing would not restore trust in it.",
            v.standing.integrity.as_str()
        );
    }
    let store = &home.store;
    let vd = store.publish(&v.encode(), "assessment_verification")?;
    let st = status_report(home, id)?;
    let sd = store.publish(&st.encode(), "assessment_status")?;
    let mut new_evidence: BTreeMap<String, Digest> = BTreeMap::new();
    new_evidence.insert("status".into(), sd.clone());
    if let Ok(l) = geo_evidence::Ledger::open(&crate::prove::host_root(home))
        && let Ok(anchor) = l.anchor(crate::prove::WORKSPACE_TENANT, &format!("renewal of {id}"))
    {
        new_evidence.insert("ledger_anchor".into(), store.publish(&anchor.encode(), "anchor")?);
    }
    let _l = lock(home)?;
    let prev = renewals(home, id)?;
    let aid = Id::new(id)?;
    let mut r = AssessmentRenewal {
        v: 1,
        assessment: aid.clone(),
        seq: prev.last().map_or(1, |p| p.seq + 1),
        prev: prev.last().map(|p| p.hash.clone()),
        evidence: sa.manifest.evidence.iter().map(|e| (e.id.to_string(), e.digest.clone())).collect(),
        verification: vd.clone(),
        integrity: v.standing.integrity,
        new_evidence,
        renewed_ms: now_ms(),
        actor: Id::new(format!("host:{}", home.host_id)).unwrap_or_else(|_| Id::new("host").expect("valid id")),
        signatures: vec![],
        hash: Digest::of(b""),
    };
    r.hash = a::renewal_hash(&r);
    r.signatures = sign_status(home, &r.hash, &aid);
    let owner = format!("assessment:{id}");
    let names = [format!("renewal:{}:verification", r.seq), format!("renewal:{}:status", r.seq)];
    let mut attach: Vec<(&str, &str, &Digest)> = vec![(&owner, &names[0], &vd), (&owner, &names[1], &sd)];
    let anchor_name = format!("renewal:{}:anchor", r.seq);
    if let Some(d) = r.new_evidence.get("ledger_anchor") {
        attach.push((&owner, &anchor_name, d));
    }
    let key = format!("{id}/{:08}", r.seq);
    let rb = r.encode();
    store.commit_records(&attach, &[(NS_RENEWALS, &key, &rb)], &[])?;
    Ok(json!({"id": id, "seq": r.seq, "hash": r.hash.as_str(),
        "headline": "Renewed: today's check of the report, a fresh signed status and an anchor of the evidence ledger are kept with it. This does not prove when the report was first signed."}))
}

/// This computer's public key and key log, to hand to someone who will check
/// reports from it (they should get them from you directly).
pub fn export_key(home: &Home, out: &Path) -> Result<J> {
    let k = own_key(home)?;
    if let Some(d) = out.parent() {
        std::fs::create_dir_all(d)?;
    }
    std::fs::write(out, k.encode())?;
    let log_path = out.with_extension("log.jsonl");
    let log: Vec<u8> = own_key_log(home)?.iter().flat_map(|e| [e.encode(), b"\n".to_vec()].concat()).collect();
    std::fs::write(&log_path, log)?;
    Ok(json!({"key": k.key.as_str(), "file": out.to_string_lossy(), "key_log": log_path.to_string_lossy(),
        "headline": "Saved this computer's public key and key log. Give them to the people who will check your reports, by a route you trust."}))
}

// ------------------------------------------------------------ CI

/// `geo ci --assessment DIR`: create the report of the check CI just ran and
/// export it (no private evidence) into `dir`, so it can be kept as a release
/// artifact. Returns `{id, dir, html, outcome}` or `{error}`; the caller
/// decides the exit code (ADR-0046: a requested report that could not be
/// written never exits as if it had been).
pub fn for_ci(home: &Home, check: Option<&str>, dir: &Path) -> J {
    let Some(check) = check else {
        return json!({"error": "no check ran, so there is no report to write"});
    };
    let made = create(home, check).and_then(|r| {
        let id = r["id"].as_str().unwrap_or_default().to_string();
        let e = export(home, &id, Some(dir), &ExportOptions::default())?;
        Ok(json!({"id": id, "dir": e["dir"], "html": dir.join("report.html").to_string_lossy(),
            "bundle": dir.join("bundle.json").to_string_lossy(), "outcome": r["outcome"], "signed": r["signed"],
            "included": e["included"], "withheld": e["withheld"]}))
    });
    made.unwrap_or_else(|e| json!({"error": format!("{e:#}")}))
}

/// `2026-09-29 14:02 UTC` (the same formatting the reports use).
pub fn fmt_time(ms: u64) -> String {
    geo_verify::assessment::fmt_utc(ms)
}
