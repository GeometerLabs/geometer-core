//! The ledger: segment files per tenant, appended under a file lock.
//!
//! Layout under the ledger root:
//!
//! ```text
//! ledger-id                     random id of this ledger (cited by links)
//! keys/                         signing key secrets and the key log
//! tenants/<name>-<hash>/
//!   tenant.txt                  the tenant id
//!   seg-<first seq>.jsonl       canonical LedgerEntry per line
//!   checkpoints.jsonl           signed checkpoints kept beside the ledger
//!   anchors.jsonl               a local note of anchors exported (not authoritative)
//!   loss.jsonl                  storage losses already recorded in the chain
//!   payloads/<seq>.json         authorized replay payloads under salted commitments
//! ```

use crate::custody::SecretStore;
use crate::keys::Keys;
use crate::policy::{DAY_MS, Policy};
use crate::vault::Vault;
use crate::{Clock, EvidenceError, Result, now_ms, random_hex, write_atomic};
use ed25519_dalek::Signer;
use geo_contracts::{
    Anchor, Canon, Checkpoint, Digest, EvidenceGap, EvidenceKind, EvidenceLink, Id, LedgerEntry, PayloadCommitment,
    PayloadState,
};
use geo_verify::entry_hash;
use sha2::Digest as _;
use std::fs::OpenOptions;
use std::io::Write;
use std::path::{Path, PathBuf};

/// Who is asking.
///
/// - `Operator`: code that holds the ledger in process (it already owns the
///   store): every action on every tenant.
/// - `Tenant`: a caller that declares one tenant scope; it is refused other
///   tenants. A declared scope, not an authenticated identity (kept for
///   callers that already scope themselves).
/// - `Grant`: an authenticated credential ([`Ledger::authenticate`]) with a
///   role: operator, or export-only reader (status and export of its tenants,
///   no payloads, deletion, publication or keys). See [`crate::access`].
#[derive(Debug, Clone, PartialEq)]
pub enum Access {
    Operator,
    Tenant(String),
    Grant(crate::access::Grant),
}

impl Access {
    /// The tenant scope only (any action).
    pub fn check(&self, tenant: &str) -> Result<()> {
        match self {
            Access::Operator => Ok(()),
            Access::Tenant(t) if t == tenant => Ok(()),
            Access::Tenant(t) => {
                Err(EvidenceError::Denied(format!("access for tenant {t} does not include tenant {tenant}")))
            }
            Access::Grant(g) => g.allow(crate::access::Action::Status, tenant),
        }
    }

    /// One action on one tenant: the role and the tenant scope.
    pub fn allow(&self, action: crate::access::Action, tenant: &str) -> Result<()> {
        match self {
            Access::Grant(g) => g.allow(action, tenant),
            other => other.check(tenant),
        }
    }
}

/// An entry to append.
#[derive(Debug, Clone)]
pub struct NewEntry {
    pub kind: EvidenceKind,
    pub subject: String,
    pub body_type: String,
    /// Canonical JSON of the record named by `body_type`. Secrets are redacted before this point.
    pub body: String,
    /// The authorized replay payload, stored apart under a salted commitment.
    pub payload: Option<Vec<u8>>,
    pub links: Vec<EvidenceLink>,
    pub at_ms: Option<u64>,
}

impl NewEntry {
    pub fn new(kind: EvidenceKind, subject: &str, body_type: &str, body: impl Into<String>) -> NewEntry {
        NewEntry {
            kind,
            subject: subject.into(),
            body_type: body_type.into(),
            body: body.into(),
            payload: None,
            links: vec![],
            at_ms: None,
        }
    }
    pub fn payload(mut self, p: Vec<u8>) -> Self {
        self.payload = Some(p);
        self
    }
    pub fn link(mut self, l: EvidenceLink) -> Self {
        self.links.push(l);
        self
    }
    pub fn at(mut self, ms: u64) -> Self {
        self.at_ms = Some(ms);
        self
    }
}

/// What a scan of one tenant's storage found.
#[derive(Debug, Clone, Default)]
pub struct Scan {
    pub entries: Vec<LedgerEntry>,
    /// Storage losses seen now: a missing segment or unreadable lines
    /// (`missing_segment`) and a tail that a signed checkpoint proves existed
    /// (`missing_tail`).
    pub gaps: Vec<EvidenceGap>,
    pub segments: usize,
    pub unreadable_lines: usize,
    /// Ranges the retention policy removed: (first, last, hash of the last).
    pub removed: Vec<(u64, u64, Digest)>,
}

#[derive(Debug, Clone)]
pub struct PayloadView {
    pub state: PayloadState,
    pub bytes: Option<Vec<u8>>,
    pub view: Option<String>,
    /// Whether the retained bytes match the entry's commitment (None when none are retained).
    pub commitment_ok: Option<bool>,
    /// A tombstone entry records the deletion or redaction.
    pub tombstoned: bool,
    pub note: String,
    /// The payload is stored encrypted (version 2); false for payloads written
    /// before encryption existed, until maintenance re-seals them.
    pub encrypted: bool,
    /// Why a retained, encrypted payload cannot be opened here.
    pub locked: Option<crate::vault::Locked>,
}

/// How hard an append tries before it gives up and owes a gap instead
/// (plan 9.3 M6: a best-effort write must never imply a complete record).
#[derive(Debug, Clone)]
pub struct RetryPolicy {
    /// Total attempts, the first included.
    pub attempts: u32,
    /// Wait before the second attempt; doubled for each further one.
    pub first_backoff_ms: u64,
    pub max_backoff_ms: u64,
}

impl Default for RetryPolicy {
    fn default() -> Self {
        // Worst case about 0.1 s on a failing disk: the Guard appends in its request path.
        RetryPolicy { attempts: 4, first_backoff_ms: 5, max_backoff_ms: 80 }
    }
}

/// An entry that could not be written: recorded as a `gap` entry by the next
/// append that succeeds (in this process from memory, in a later one from the
/// tenant's `pending-gaps.jsonl`). A failure that loses both (the process dies
/// before the journal is written) is not detectable from the ledger.
#[derive(Debug, Clone)]
struct OwedGap {
    id: String,
    tenant: String,
    body: serde_json::Value,
}

pub struct Ledger {
    root: PathBuf,
    id: String,
    keys: Keys,
    store: std::sync::Arc<dyn SecretStore>,
    policy: Policy,
    clock: Clock,
    /// Set while maintenance runs, so its own tombstones do not start it again.
    pub(crate) maintaining: std::sync::atomic::AtomicBool,
    segment_size: usize,
    checkpoint_every: u64,
    retry: RetryPolicy,
    owed: std::sync::Mutex<Vec<OwedGap>>,
    /// Test hook: fail the next n segment writes as a full or broken disk would.
    fail_writes: std::sync::atomic::AtomicU32,
    /// (file length, highest seq) of each tenant's checkpoints file, so an
    /// append reads only checkpoints written since it last looked.
    cp_cache: std::sync::Mutex<std::collections::HashMap<PathBuf, (u64, u64)>>,
}

/// The end of a tenant's active storage, read under the lock.
struct Tail {
    /// The last segment file and its byte length.
    seg: Option<(PathBuf, u64)>,
    /// Complete lines in the last segment.
    lines: usize,
    head: Option<LedgerEntry>,
}

fn hexname(s: &str) -> String {
    let safe: String =
        s.chars().map(|c| if c.is_ascii_alphanumeric() || c == '-' { c } else { '_' }).take(40).collect();
    format!("{safe}-{}", &hex::encode(sha2::Sha256::digest(s.as_bytes()))[..8])
}

fn zero() -> Digest {
    Digest::parse(&format!("sha256:{}", "0".repeat(64))).expect("valid digest")
}

impl Ledger {
    /// Open (creating on first use) the ledger under `root`. No setup: the
    /// signing key is created when the first checkpoint needs it. Secrets are
    /// kept where the root's custody setting says (files by default).
    pub fn open(root: &Path) -> Result<Ledger> {
        Self::open_inner(root, None)
    }

    /// [`Ledger::open`] with its secrets in `store` (tests use a
    /// [`crate::custody::MemoryStore`]; nothing touches the real Keychain).
    pub fn open_with_store(root: &Path, store: std::sync::Arc<dyn SecretStore>) -> Result<Ledger> {
        Self::open_inner(root, Some(store))
    }

    fn open_inner(root: &Path, store: Option<std::sync::Arc<dyn SecretStore>>) -> Result<Ledger> {
        std::fs::create_dir_all(root.join("tenants"))?;
        let idf = root.join("ledger-id");
        let id = match std::fs::read_to_string(&idf) {
            Ok(s) if !s.trim().is_empty() => s.trim().to_string(),
            _ => {
                let id = format!("ledger-{}", random_hex(8)?);
                // Two processes may race here; create_new keeps the first.
                match OpenOptions::new().write(true).create_new(true).open(&idf) {
                    Ok(mut f) => {
                        f.write_all(id.as_bytes())?;
                        id
                    }
                    Err(_) => std::fs::read_to_string(&idf)?.trim().to_string(),
                }
            }
        };
        let store = store.unwrap_or_else(|| crate::custody::configured(root, &id));
        let clock: Clock = std::sync::Arc::new(now_ms);
        Ok(Ledger {
            root: root.to_path_buf(),
            keys: Keys::open_with(root, store.clone(), clock.clone())?,
            id,
            store,
            policy: Policy::load(root),
            clock,
            maintaining: std::sync::atomic::AtomicBool::new(false),
            segment_size: 500,
            checkpoint_every: 32,
            retry: RetryPolicy::default(),
            owed: std::sync::Mutex::new(vec![]),
            fail_writes: std::sync::atomic::AtomicU32::new(0),
            cp_cache: std::sync::Mutex::new(Default::default()),
        })
    }

    /// Use another clock (tests of schedules and retention).
    pub fn with_clock(mut self, clock: Clock) -> Self {
        self.keys = Keys::open_with(&self.root, self.store.clone(), clock.clone()).unwrap_or(self.keys);
        self.clock = clock;
        self
    }

    /// Replace the policy for this handle and save it in the ledger root.
    pub fn set_policy(&mut self, p: Policy) -> Result<()> {
        p.save(&self.root)?;
        self.policy = p;
        Ok(())
    }

    pub fn policy(&self) -> &Policy {
        &self.policy
    }

    /// Where this ledger's secrets are.
    pub fn store(&self) -> &std::sync::Arc<dyn SecretStore> {
        &self.store
    }

    pub(crate) fn now(&self) -> u64 {
        (self.clock)()
    }

    pub(crate) fn tenant_path(&self, tenant: &str) -> Result<PathBuf> {
        self.tenant_dir(tenant)
    }

    pub fn with_retry(mut self, r: RetryPolicy) -> Self {
        self.retry = r;
        self
    }

    /// Test hook: the next `n` writes of entries fail as a full disk would.
    #[doc(hidden)]
    pub fn inject_write_failures(&self, n: u32) {
        self.fail_writes.store(n, std::sync::atomic::Ordering::SeqCst);
    }

    /// Check an evidence credential (see [`crate::access`]).
    pub fn authenticate(&self, token: &str) -> Result<Access> {
        crate::access::authenticate(&self.root, token, self.now()).map(Access::Grant)
    }

    /// Make a credential: an operator, or an export-only reader of `tenants`.
    /// Returns its record and the token, which is shown once and not stored.
    pub fn add_credential(
        &self,
        access: &Access,
        role: crate::access::Role,
        tenants: &[String],
        label: &str,
        expires_ms: Option<u64>,
    ) -> Result<(crate::access::Principal, String)> {
        self.manage_access(access)?;
        crate::access::add(&self.root, role, tenants, label, expires_ms, self.now())
    }

    pub fn revoke_credential(&self, access: &Access, id: &str) -> Result<()> {
        self.manage_access(access)?;
        crate::access::revoke(&self.root, id, self.now())
    }

    pub fn credentials(&self, access: &Access) -> Result<Vec<crate::access::Principal>> {
        self.manage_access(access)?;
        Ok(crate::access::list(&self.root))
    }

    /// The operator's own token, made on first use and kept in custody.
    pub fn operator_token(&self, access: &Access) -> Result<String> {
        self.manage_access(access)?;
        if let Some(t) = self.store.get(crate::access::OPERATOR_SECRET)?
            && let Ok(t) = String::from_utf8(t.bytes().to_vec())
            && crate::access::authenticate(&self.root, &t, self.now()).is_ok()
        {
            return Ok(t);
        }
        let (_, token) = crate::access::add(
            &self.root,
            crate::access::Role::Operator,
            &[],
            "the owner of this computer",
            None,
            self.now(),
        )?;
        self.store.put(crate::access::OPERATOR_SECRET, token.as_bytes())?;
        Ok(token)
    }

    fn manage_access(&self, access: &Access) -> Result<()> {
        match access {
            Access::Operator => Ok(()),
            Access::Grant(g) if g.role == crate::access::Role::Operator => Ok(()),
            _ => Err(EvidenceError::Denied("only the operator may manage who has access".into())),
        }
    }

    /// Gaps owed in this process (entries that could not be written yet).
    pub fn owed_gaps(&self) -> usize {
        self.owed.lock().map(|v| v.len()).unwrap_or(0)
    }

    pub fn with_segment_size(mut self, n: usize) -> Self {
        self.segment_size = n.max(1);
        self
    }

    pub fn with_checkpoint_every(mut self, n: u64) -> Self {
        self.checkpoint_every = n.max(1);
        self
    }

    pub fn root(&self) -> &Path {
        &self.root
    }

    pub fn id(&self) -> &str {
        &self.id
    }

    pub fn keys(&self) -> &Keys {
        &self.keys
    }

    fn tenant_dir(&self, tenant: &str) -> Result<PathBuf> {
        Id::new(tenant).map_err(|e| EvidenceError::Invalid(format!("tenant: {e}")))?;
        Ok(self.root.join("tenants").join(hexname(tenant)))
    }

    fn ensure_tenant_dir(&self, tenant: &str) -> Result<PathBuf> {
        let d = self.tenant_dir(tenant)?;
        std::fs::create_dir_all(d.join("payloads"))?;
        let t = d.join("tenant.txt");
        if !t.exists() {
            write_atomic(&t, tenant.as_bytes(), false)?;
        }
        Ok(d)
    }

    fn lock(&self, dir: &Path) -> Result<std::fs::File> {
        let f = OpenOptions::new().create(true).truncate(false).write(true).open(dir.join("lock"))?;
        f.lock()?;
        Ok(f)
    }

    /// Tenants that have a partition here.
    pub fn tenants(&self) -> Result<Vec<String>> {
        let mut out = vec![];
        let d = self.root.join("tenants");
        if let Ok(rd) = std::fs::read_dir(&d) {
            for e in rd.flatten() {
                if let Ok(t) = std::fs::read_to_string(e.path().join("tenant.txt")) {
                    out.push(t.trim().to_string());
                }
            }
        }
        out.sort();
        Ok(out)
    }

    pub(crate) fn segments_in(dir: &Path) -> Vec<(u64, PathBuf)> {
        std::fs::read_dir(dir)
            .into_iter()
            .flatten()
            .flatten()
            .filter_map(|e| {
                let n = e.file_name().to_string_lossy().into_owned();
                let s = n.strip_prefix("seg-")?.strip_suffix(".jsonl")?.parse::<u64>().ok()?;
                Some((s, e.path()))
            })
            .collect()
    }

    /// Every segment of a tenant, archived ones first (archival moves the
    /// oldest; the newest is never archived), in sequence order.
    fn segments(dir: &Path) -> Vec<(u64, PathBuf)> {
        let mut v = Self::segments_in(&dir.join("archive"));
        v.extend(Self::segments_in(dir));
        v.sort();
        v
    }

    /// Segments still in the tenant's directory (not archived), in order.
    pub(crate) fn active_segments(dir: &Path) -> Vec<(u64, PathBuf)> {
        let mut v = Self::segments_in(dir);
        v.sort();
        v
    }

    /// Ranges removed by the retention policy: (first, last, hash of last).
    pub(crate) fn removed_ranges(dir: &Path) -> Vec<(u64, u64, Digest)> {
        std::fs::read_to_string(dir.join("retention.jsonl"))
            .unwrap_or_default()
            .lines()
            .filter_map(|l| serde_json::from_str::<serde_json::Value>(l).ok())
            .filter_map(|v| Some((v["from"].as_u64()?, v["to"].as_u64()?, Digest::parse(v["last_hash"].as_str()?)?)))
            .collect()
    }

    fn read_segment(p: &Path) -> (Vec<LedgerEntry>, usize) {
        let Ok(text) = std::fs::read_to_string(p) else { return (vec![], 1) };
        let mut bad = 0;
        let mut out = vec![];
        for l in text.lines().filter(|l| !l.trim().is_empty()) {
            match LedgerEntry::decode(l.as_bytes()) {
                Ok(e) => out.push(e),
                Err(_) => bad += 1,
            }
        }
        (out, bad)
    }

    fn read_checkpoints(dir: &Path) -> Vec<Checkpoint> {
        std::fs::read_to_string(dir.join("checkpoints.jsonl"))
            .unwrap_or_default()
            .lines()
            .filter_map(|l| Checkpoint::decode(l.as_bytes()).ok())
            .collect()
    }

    fn recorded_loss(dir: &Path) -> u64 {
        std::fs::read_to_string(dir.join("loss.jsonl"))
            .unwrap_or_default()
            .lines()
            .filter_map(|l| serde_json::from_str::<serde_json::Value>(l).ok())
            .filter_map(|v| v["checkpoint_seq"].as_u64())
            .max()
            .unwrap_or(0)
    }

    /// Everything stored for one tenant, with the storage losses seen now.
    pub fn scan(&self, tenant: &str) -> Result<Scan> {
        let dir = self.tenant_dir(tenant)?;
        let mut scan = Scan::default();
        if !dir.exists() {
            return Ok(scan);
        }
        let segs = Self::segments(&dir);
        scan.segments = segs.len();
        for (_, p) in &segs {
            let (mut es, bad) = Self::read_segment(p);
            scan.unreadable_lines += bad;
            scan.entries.append(&mut es);
        }
        scan.entries.sort_by_key(|e| e.seq);
        scan.removed = Self::removed_ranges(&dir);
        for (a, b, _) in &scan.removed {
            scan.gaps.push(EvidenceGap {
                kind: "retention".into(),
                from_seq: *a,
                to_seq: Some(*b),
                detail: format!("entries {a} to {b} were removed under the retention policy; the removal is recorded"),
            });
        }
        let mut expected = 1u64;
        for e in &scan.entries {
            // A range the retention policy removed is a recorded removal, not a loss.
            while let Some((_, b, _)) =
                scan.removed.iter().find(|(a, b, _)| *a <= expected && *b >= expected && *b < e.seq)
            {
                expected = b + 1;
            }
            if e.seq > expected {
                scan.gaps.push(EvidenceGap {
                    kind: "missing_segment".into(),
                    from_seq: expected,
                    to_seq: Some(e.seq - 1),
                    detail: format!(
                        "entries {expected} to {} are not in storage (a lost or unreadable segment)",
                        e.seq - 1
                    ),
                });
            }
            expected = e.seq + 1;
        }
        let head = expected - 1;
        let cps = Self::read_checkpoints(&dir);
        let lost = Self::recorded_loss(&dir);
        if let Some(max) = cps.iter().map(|c| c.seq).filter(|s| *s > lost).max()
            && max > head
        {
            scan.gaps.push(EvidenceGap {
                kind: "missing_tail".into(),
                from_seq: head + 1,
                to_seq: Some(max),
                detail: format!(
                    "a signed checkpoint shows entries up to {max} existed but storage ends at {head}: the tail was lost"
                ),
            });
        }
        Ok(scan)
    }

    /// The end of the active storage: the last segment, its complete lines and
    /// the head entry. Only the last line is decoded (the whole segment only
    /// when that line does not decode), so an append does not re-read history.
    fn tail_of(dir: &Path) -> Tail {
        let segs = Self::segments(dir);
        let mut t = Tail { seg: None, lines: 0, head: None };
        for (i, (_, p)) in segs.iter().enumerate().rev() {
            let Ok(bytes) = std::fs::read(p) else { continue };
            if i + 1 == segs.len() {
                t.seg = Some((p.clone(), bytes.len() as u64));
                t.lines = bytes.iter().filter(|b| **b == b'\n').count();
            }
            if let Some(e) = last_entry(&bytes) {
                t.head = Some(e);
                return t;
            }
        }
        t
    }

    fn head_of(dir: &Path) -> Option<LedgerEntry> {
        Self::tail_of(dir).head
    }

    /// The last entry of a tenant, if any.
    pub fn head(&self, tenant: &str) -> Result<Option<LedgerEntry>> {
        Ok(Self::head_of(&self.tenant_dir(tenant)?))
    }

    /// Append a line to a side file (checkpoints, losses, journals).
    fn write_line(path: &Path, bytes: &[u8]) -> Result<()> {
        let mut f = OpenOptions::new().create(true).append(true).open(path)?;
        let mut line = bytes.to_vec();
        line.push(b'\n');
        f.write_all(&line)?;
        f.sync_data()?;
        Ok(())
    }

    /// Append one encoded entry to a segment. On any failure the segment is
    /// cut back to its previous length, so no torn line is left for the next
    /// entry to be glued onto.
    fn put_line(&self, path: &Path, prior_len: u64, bytes: &[u8]) -> Result<()> {
        use std::sync::atomic::Ordering::SeqCst;
        let injected = self.fail_writes.fetch_update(SeqCst, SeqCst, |n| n.checked_sub(1)).is_ok();
        let mut f = OpenOptions::new().create(true).append(true).open(path)?;
        let mut line = bytes.to_vec();
        line.push(b'\n');
        let r = if injected {
            // A disk that takes part of a write and then fails: half the line lands.
            let _ = f.write_all(&line[..line.len() / 2]);
            Err(std::io::Error::other("the disk refused the write (injected failure)"))
        } else {
            f.write_all(&line).and_then(|_| f.sync_data())
        };
        if let Err(e) = r {
            let _ = f.set_len(prior_len);
            let _ = f.sync_data();
            return Err(e.into());
        }
        Ok(())
    }

    fn seal(mut e: LedgerEntry) -> LedgerEntry {
        e.hash = zero();
        e.hash = entry_hash(&e);
        e
    }

    fn put(&self, dir: &Path, tail: &mut Tail, e: &LedgerEntry) -> Result<()> {
        let (target, prior) = match &tail.seg {
            Some((p, len)) if tail.lines < self.segment_size => (p.clone(), *len),
            _ => {
                let p = dir.join(format!("seg-{:020}.jsonl", e.seq));
                let len = std::fs::metadata(&p).map(|m| m.len()).unwrap_or(0);
                (p, len)
            }
        };
        let bytes = e.encode();
        self.put_line(&target, prior, &bytes)?;
        if tail.seg.as_ref().is_none_or(|(p, _)| *p != target) {
            tail.lines = 0;
        }
        tail.seg = Some((target, prior + bytes.len() as u64 + 1));
        tail.lines += 1;
        tail.head = Some(e.clone());
        Ok(())
    }

    /// Cut a final line that has no newline (a write interrupted by a crash).
    /// Returns the number of bytes removed.
    fn repair_torn(tail: &mut Tail) -> Result<Option<u64>> {
        let Some((p, len)) = tail.seg.clone() else { return Ok(None) };
        if len == 0 {
            return Ok(None);
        }
        let bytes = std::fs::read(&p)?;
        if bytes.last() == Some(&b'\n') {
            return Ok(None);
        }
        let keep = bytes.iter().rposition(|b| *b == b'\n').map_or(0, |i| i + 1) as u64;
        let f = OpenOptions::new().write(true).open(&p)?;
        f.set_len(keep)?;
        f.sync_data()?;
        tail.seg = Some((p, keep));
        Ok(Some(len - keep))
    }

    fn put_gap(
        &self,
        dir: &Path,
        tail: &mut Tail,
        tenant: &Id,
        body_type: &str,
        body: &serde_json::Value,
    ) -> Result<LedgerEntry> {
        let g = Self::seal(LedgerEntry {
            v: 1,
            tenant: tenant.clone(),
            seq: tail.head.as_ref().map_or(0, |h| h.seq) + 1,
            prev: tail.head.as_ref().map(|h| h.hash.clone()),
            kind: EvidenceKind::Gap,
            subject: "storage".into(),
            at_ms: self.now(),
            body_type: body_type.into(),
            body: body.to_string(),
            payload: None,
            links: vec![],
            hash: zero(),
        });
        self.put(dir, tail, &g)?;
        Ok(g)
    }

    /// The highest checkpoint sequence beside the ledger. Reads only what was
    /// added to the checkpoints file since the last call (it is append-only;
    /// a shorter file is read again from the start).
    fn max_checkpoint_seq(&self, dir: &Path) -> u64 {
        use std::io::{Read, Seek, SeekFrom};
        let path = dir.join("checkpoints.jsonl");
        let len = std::fs::metadata(&path).map(|m| m.len()).unwrap_or(0);
        let mut cache = self.cp_cache.lock().unwrap_or_else(|e| e.into_inner());
        let (from, mut max) = match cache.get(&path) {
            Some((l, m)) if *l <= len => (*l, *m),
            _ => (0, 0),
        };
        if len > from
            && let Ok(mut f) = std::fs::File::open(&path)
            && f.seek(SeekFrom::Start(from)).is_ok()
        {
            let mut buf = vec![];
            if f.read_to_end(&mut buf).is_ok() {
                // Complete lines only; a line still being written is read next time.
                let complete = buf.iter().rposition(|b| *b == b'\n').map_or(0, |i| i + 1);
                for l in buf[..complete].split(|b| *b == b'\n') {
                    if let Ok(c) = Checkpoint::decode(l) {
                        max = max.max(c.seq);
                    }
                }
                cache.insert(path, (from + complete as u64, max));
            }
        }
        max
    }

    /// The last checkpoint written beside the ledger (read from the file's end).
    fn last_checkpoint(dir: &Path) -> Option<Checkpoint> {
        use std::io::{Read, Seek, SeekFrom};
        let mut f = std::fs::File::open(dir.join("checkpoints.jsonl")).ok()?;
        let len = f.metadata().ok()?.len();
        let from = len.saturating_sub(16 * 1024);
        f.seek(SeekFrom::Start(from)).ok()?;
        let mut buf = vec![];
        f.read_to_end(&mut buf).ok()?;
        buf.split(|b| *b == b'\n').rev().find_map(|l| Checkpoint::decode(l).ok())
    }

    /// Gaps owed to this tenant: the journal beside its storage (a failure in
    /// another or an earlier process) and this process's own.
    fn owed_for(&self, dir: &Path, tenant: &str) -> Vec<OwedGap> {
        let mut out: Vec<OwedGap> = std::fs::read_to_string(dir.join("pending-gaps.jsonl"))
            .unwrap_or_default()
            .lines()
            .filter_map(|l| serde_json::from_str::<serde_json::Value>(l).ok())
            .filter_map(|b| Some(OwedGap { id: b["owed"].as_str()?.to_string(), tenant: tenant.into(), body: b }))
            .collect();
        if let Ok(mem) = self.owed.lock() {
            for g in mem.iter().filter(|g| g.tenant == tenant) {
                if !out.iter().any(|o| o.id == g.id) {
                    out.push(g.clone());
                }
            }
        }
        out
    }

    /// A gap was recorded: forget it in memory and in the journal.
    fn settle_owed(&self, dir: &Path, tenant: &str, id: &str) {
        if let Ok(mut mem) = self.owed.lock() {
            mem.retain(|g| !(g.tenant == tenant && g.id == id));
        }
        let j = dir.join("pending-gaps.jsonl");
        if let Ok(text) = std::fs::read_to_string(&j) {
            let rest: Vec<&str> = text
                .lines()
                .filter(|l| {
                    serde_json::from_str::<serde_json::Value>(l).ok().and_then(|b| b["owed"].as_str().map(|x| x != id))
                        != Some(false)
                })
                .collect();
            let _ = if rest.iter().all(|l| l.trim().is_empty()) {
                std::fs::remove_file(&j).map_err(EvidenceError::from)
            } else {
                write_atomic(&j, format!("{}\n", rest.join("\n")).as_bytes(), false)
            };
        }
    }

    /// An entry could not be written: a gap is owed in its place.
    fn owe_gap(&self, tenant: &str, ne: &NewEntry, attempts: u32, err: &str) {
        let id = random_hex(8).unwrap_or_else(|_| now_ms().to_string());
        let body = serde_json::json!({
            "kind": "append_failed", "owed": id, "subject": ne.subject, "entry_kind": ne.kind.as_str(),
            "body_type": ne.body_type, "at_ms": ne.at_ms.unwrap_or_else(|| self.now()), "attempts": attempts, "error": err,
            "had_payload": ne.payload.is_some(),
            "detail": format!("an entry ({} about {}) could not be written after {attempts} attempts; what it recorded is missing from this record", ne.body_type, ne.subject),
        });
        // The journal lets a later process record the gap too; it may fail on the same broken disk.
        if let Ok(dir) = self.tenant_dir(tenant)
            && dir.exists()
        {
            let _ = Self::write_line(&dir.join("pending-gaps.jsonl"), body.to_string().as_bytes());
        }
        if let Ok(mut v) = self.owed.lock() {
            v.push(OwedGap { id, tenant: tenant.into(), body });
        }
    }

    /// Append one entry, serialized across processes. Storage failures are
    /// retried with backoff ([`RetryPolicy`]); when every attempt fails the
    /// call returns the error and a `gap` entry is owed: the next append that
    /// succeeds records it before anything else, so a best-effort write never
    /// reads as a complete record. Also recorded first, when found: a storage
    /// loss that a retained checkpoint proves, and a line torn by a crash.
    pub fn append(&self, tenant: &str, ne: NewEntry) -> Result<LedgerEntry> {
        Id::new(tenant).map_err(|e| EvidenceError::Invalid(format!("tenant: {e}")))?;
        let attempts = self.retry.attempts.max(1);
        let mut wait = self.retry.first_backoff_ms;
        let mut last = String::new();
        for i in 0..attempts {
            if i > 0 {
                std::thread::sleep(std::time::Duration::from_millis(wait));
                wait = wait.saturating_mul(4).min(self.retry.max_backoff_ms.max(1));
            }
            match self.try_append(tenant, &ne) {
                Ok(e) => {
                    if e.seq % self.checkpoint_every == 0 {
                        // After the lock is released, and never failing the append: a copy of the
                        // checkpoint to the second location, then upkeep (at most hourly).
                        let _ = self.copy_anchor(tenant);
                        self.maintain_if_due(tenant);
                    }
                    return Ok(e);
                }
                Err(EvidenceError::Io(m)) => last = m,
                Err(other) => return Err(other),
            }
        }
        self.owe_gap(tenant, &ne, attempts, &last);
        Err(EvidenceError::Io(format!(
            "could not record a {} entry after {attempts} attempts ({last}); a gap is recorded in its place by the next write that succeeds",
            ne.body_type
        )))
    }

    fn try_append(&self, tenant: &str, ne: &NewEntry) -> Result<LedgerEntry> {
        let dir = self.ensure_tenant_dir(tenant)?;
        let _l = self.lock(&dir)?;
        let tenant_id = Id::new(tenant).map_err(|e| EvidenceError::Invalid(e.to_string()))?;
        let mut tail = Self::tail_of(&dir);
        let torn = Self::repair_torn(&mut tail)?;
        let head_seq = tail.head.as_ref().map_or(0, |h| h.seq);

        let lost = Self::recorded_loss(&dir);
        let max = self.max_checkpoint_seq(&dir);
        if max > lost && max > head_seq {
            let body = serde_json::json!({"kind": "tail_loss", "lost_after": head_seq, "checkpoint_seq": max,
                "detail": format!("storage ends at entry {head_seq} but a signed checkpoint shows entries up to {max} existed; they are lost and cannot be recovered from here")});
            self.put_gap(&dir, &mut tail, &tenant_id, "StorageLoss", &body)?;
            Self::write_line(&dir.join("loss.jsonl"), body.to_string().as_bytes())?;
        }
        if let Some(removed) = torn {
            let body = serde_json::json!({"kind": "torn_write", "removed_bytes": removed,
                "detail": "an earlier write was interrupted before it finished (for example the computer stopped); its incomplete line was removed, so what it recorded is missing"});
            self.put_gap(&dir, &mut tail, &tenant_id, "TornWrite", &body)?;
        }
        for g in self.owed_for(&dir, tenant) {
            self.put_gap(&dir, &mut tail, &tenant_id, "AppendFailed", &g.body)?;
            self.settle_owed(&dir, tenant, &g.id);
        }

        let seq = tail.head.as_ref().map_or(0, |h| h.seq) + 1;
        let prev = tail.head.as_ref().map(|h| h.hash.clone());
        let payload_file = dir.join("payloads").join(format!("{seq:020}.json"));
        let payload = match &ne.payload {
            Some(bytes) => {
                let salt = random_hex(16)?;
                let digest = commitment(&salt, bytes);
                let plain = zeroize::Zeroizing::new(
                    serde_json::json!({"salt": salt, "data": hex::encode(bytes)}).to_string().into_bytes(),
                );
                let now = self.now();
                let doc = match Vault::new(&self.root, &*self.store).seal_payload(
                    tenant,
                    &dir,
                    seq,
                    digest.as_str(),
                    &plain,
                    now,
                    self.policy.data_key_rotate_days.map(|d| d * DAY_MS),
                ) {
                    Ok(d) => d,
                    // Never written in the clear: the entry is kept and says the payload is not.
                    Err(e) => serde_json::json!({"v": 2, "seq": seq, "state": "not_retained", "at_ms": now,
                        "reason": format!("it could not be encrypted when it was recorded ({e}), so it was not kept")}),
                };
                write_atomic(&payload_file, doc.to_string().as_bytes(), true)?;
                Some(PayloadCommitment { digest, size: bytes.len() as u64 })
            }
            None => None,
        };
        let e = Self::seal(LedgerEntry {
            v: 1,
            tenant: tenant_id,
            seq,
            prev,
            kind: ne.kind,
            subject: ne.subject.clone(),
            at_ms: ne.at_ms.unwrap_or_else(|| self.now()),
            body_type: ne.body_type.clone(),
            body: ne.body.clone(),
            payload,
            links: ne.links.clone(),
            hash: zero(),
        });
        if let Err(err) = self.put(&dir, &mut tail, &e) {
            if ne.payload.is_some() {
                // No entry commits to it: the payload must not outlive the failed write.
                let _ = std::fs::remove_file(&payload_file);
            }
            return Err(err);
        }
        if seq % self.checkpoint_every == 0 {
            // A missing key must not stop recording; the next checkpoint will retry.
            let _ = self.checkpoint_locked(&dir, tenant, &e);
        }
        Ok(e)
    }

    fn checkpoint_locked(&self, dir: &Path, tenant: &str, head: &LedgerEntry) -> Result<Checkpoint> {
        let profile = self.keys.profile()?;
        let classical = profile == crate::suite::CLASSICAL;
        // Reuse a checkpoint of this head only when it was signed under the profile in force.
        if let Some(c) = Self::last_checkpoint(dir).filter(|c| {
            c.seq == head.seq
                && c.head == head.hash
                && (c.profile.as_ref().map(|p| p.as_str()) == Some(profile.as_str())
                    || (classical && c.profile.is_none()))
        }) {
            return Ok(c);
        }
        let tenant_id = Id::new(tenant).map_err(|e| EvidenceError::Invalid(e.to_string()))?;
        let c = if classical {
            // The classical format, byte for byte as before suites existed.
            let (sk, key) = self.keys.signing_key()?;
            let mut c = Checkpoint {
                v: 1,
                tenant: tenant_id,
                seq: head.seq,
                head: head.hash.clone(),
                count: head.seq,
                key,
                key_log_seq: self.keys.len()?,
                at_ms: self.now(),
                sig: String::new(),
                profile: None,
                sigs: None,
            };
            c.sig = hex::encode(sk.sign(&geo_verify::checkpoint_message(&c)).to_bytes());
            c
        } else {
            // Version 2: one signature per suite the profile requires, over the checkpoint's digest.
            let need = crate::suite::profile_suites(&profile)
                .ok_or_else(|| EvidenceError::Key(format!("unsupported profile {profile}")))?;
            let mut c = Checkpoint {
                v: 2,
                tenant: tenant_id,
                seq: head.seq,
                head: head.hash.clone(),
                count: head.seq,
                key: Id::new("key:pending").expect("id"),
                key_log_seq: self.keys.len()?,
                at_ms: self.now(),
                sig: String::new(),
                profile: Some(Id::new(&profile).map_err(|e| EvidenceError::Invalid(e.to_string()))?),
                sigs: None,
            };
            // The first signer's id is part of the signed bytes, so it is fixed before signing.
            let first =
                self.keys.list()?.into_iter().find(|k| k.current && k.suite == need[0]).ok_or_else(|| {
                    EvidenceError::Key(format!("no current {} key", crate::suite::algorithm(need[0])))
                })?;
            c.key = Id::new(&first.id).map_err(|e| EvidenceError::Invalid(e.to_string()))?;
            let digest = geo_verify::suite::checkpoint_digest(&c);
            let sigs = self.keys.sign_suites(need, |s, _alg, key| {
                geo_verify::suite::signature_input(geo_verify::suite::CHECKPOINT_V2, &digest, &profile, s, key)
            })?;
            c.sigs = Some(sigs);
            c
        };
        Self::write_line(&dir.join("checkpoints.jsonl"), &c.encode())?;
        Ok(c)
    }

    /// Sign a checkpoint of the tenant's current head (reused when one already covers it).
    pub fn checkpoint(&self, tenant: &str) -> Result<Checkpoint> {
        let dir = self.tenant_dir(tenant)?;
        if !dir.exists() {
            return Err(EvidenceError::Invalid(format!("nothing is recorded for tenant {tenant}")));
        }
        let _l = self.lock(&dir)?;
        let head = Self::head_of(&dir)
            .ok_or_else(|| EvidenceError::Invalid(format!("nothing is recorded for tenant {tenant}")))?;
        let c = self.checkpoint_locked(&dir, tenant, &head)?;
        drop(_l);
        // A copy in the second location, when one is set (never fails the checkpoint).
        let _ = self.copy_anchor(tenant);
        Ok(c)
    }

    /// Checkpoints kept beside the ledger. Only a copy kept elsewhere is an anchor.
    pub fn checkpoints(&self, tenant: &str) -> Result<Vec<Checkpoint>> {
        Ok(Self::read_checkpoints(&self.tenant_dir(tenant)?))
    }

    /// A fresh anchor: sign a checkpoint of the current head and bundle the
    /// public key and the key log head. Save it somewhere the owner of this
    /// store cannot rewrite; verification is relative to it.
    pub fn anchor(&self, tenant: &str, note: &str) -> Result<Anchor> {
        let c = self.checkpoint(tenant)?;
        self.anchor_for(c, note)
    }

    /// An anchor for a checkpoint already signed: the checkpoint, its key's
    /// public key and the key log head it was signed under.
    pub fn anchor_for(&self, c: Checkpoint, note: &str) -> Result<Anchor> {
        let events = self.keys.events()?;
        let pk = self.keys.public_key(c.key.as_str())?;
        let head = c.key_log_seq.checked_sub(1).and_then(|i| events.get(i as usize)).map(|e| e.hash.clone());
        // A version 2 checkpoint's anchor carries every signer's public key under its suite.
        let keys = match &c.sigs {
            None => None,
            Some(sigs) => Some(
                sigs.iter()
                    .map(|s| {
                        Ok(geo_contracts::AnchorKey {
                            key: s.key.clone(),
                            suite: s.suite.clone(),
                            public_key: self.keys.public_key(s.key.as_str())?,
                        })
                    })
                    .collect::<Result<Vec<_>>>()?,
            ),
        };
        Ok(Anchor { v: 1, checkpoint: c, public_key: pk, key_log_head: head, note: note.into(), keys })
    }

    /// Require a signature profile for this ledger's checkpoints from now on
    /// (`classical`, `pq` or `hybrid`). Operator only. Checkpoints already
    /// signed keep their profile and still verify; see [`Keys::set_profile`].
    pub fn set_profile(&self, access: &Access, profile: &str) -> Result<String> {
        let operator = match access {
            Access::Operator => true,
            Access::Grant(g) => g.role == crate::access::Role::Operator,
            Access::Tenant(_) => false,
        };
        if !operator {
            return Err(EvidenceError::Denied("only the operator may change the signature profile".into()));
        }
        self.keys.set_profile(profile, &format!("signature profile set to {profile}"))
    }

    /// Note locally that an anchor was exported (informational only).
    pub fn note_anchor_saved(&self, a: &Anchor, path: &str) -> Result<()> {
        let dir = self.ensure_tenant_dir(a.checkpoint.tenant.as_str())?;
        let l = serde_json::json!({"seq": a.checkpoint.seq, "head": a.checkpoint.head.as_str(), "at_ms": self.now(), "path": path});
        Self::write_line(&dir.join("anchors.jsonl"), l.to_string().as_bytes())
    }

    /// The last anchor exported for a tenant: (seq, at_ms, path).
    pub fn last_anchor_saved(&self, tenant: &str) -> Option<(u64, u64, String)> {
        let dir = self.tenant_dir(tenant).ok()?;
        std::fs::read_to_string(dir.join("anchors.jsonl"))
            .ok()?
            .lines()
            .filter_map(|l| serde_json::from_str::<serde_json::Value>(l).ok())
            .next_back()
            .map(|v| {
                (
                    v["seq"].as_u64().unwrap_or(0),
                    v["at_ms"].as_u64().unwrap_or(0),
                    v["path"].as_str().unwrap_or("").into(),
                )
            })
    }

    /// A citation of one entry, for links between steps and ledgers.
    pub fn cite(&self, rel: &str, e: &LedgerEntry) -> EvidenceLink {
        EvidenceLink {
            rel: rel.into(),
            ledger: self.id.clone(),
            tenant: e.tenant.clone(),
            seq: e.seq,
            hash: e.hash.clone(),
        }
    }

    // ------------------------------------------------------------ payloads

    /// Whether a tombstone records that `seq`'s payload is gone (one deleted
    /// payload, or several whose data key was destroyed).
    fn tombstoned(entries: &[LedgerEntry], seq: u64) -> bool {
        entries.iter().any(|e| {
            e.kind == EvidenceKind::Tombstone
                && serde_json::from_str::<serde_json::Value>(&e.body).ok().is_some_and(|v| {
                    v["of_seq"].as_u64() == Some(seq)
                        || v["of_seqs"].as_array().is_some_and(|a| a.iter().any(|x| x.as_u64() == Some(seq)))
                })
        })
    }

    fn payload_file(dir: &Path, seq: u64) -> PathBuf {
        dir.join("payloads").join(format!("{seq:020}.json"))
    }

    /// The authorized replay payload of an entry, when retained.
    pub fn payload(&self, access: &Access, tenant: &str, seq: u64) -> Result<PayloadView> {
        access.allow(crate::access::Action::ReadPayload, tenant)?;
        let dir = self.tenant_dir(tenant)?;
        let scan = self.scan(tenant)?;
        let entry = scan
            .entries
            .iter()
            .find(|e| e.seq == seq)
            .ok_or_else(|| EvidenceError::Invalid(format!("no entry {seq} for tenant {tenant}")))?;
        let tombstoned = Self::tombstoned(&scan.entries, seq);
        let view = |state, note: &str| PayloadView {
            state,
            bytes: None,
            view: None,
            commitment_ok: None,
            tombstoned,
            note: note.into(),
            encrypted: false,
            locked: None,
        };
        let Some(commit) = &entry.payload else {
            return Ok(view(PayloadState::Deleted, "this entry never had a payload"));
        };
        let doc: Option<serde_json::Value> =
            std::fs::read(Self::payload_file(&dir, seq)).ok().and_then(|b| serde_json::from_slice(&b).ok());
        let vault = Vault::new(&self.root, &*self.store);
        let sealed =
            |d: &serde_json::Value, aad: &str| vault.open_payload(tenant, &dir, d, aad, tombstoned).map(|p| p.to_vec());
        Ok(match doc {
            Some(d) if d["state"] == "present" => {
                let encrypted = d["v"] == 2;
                let plain = if encrypted {
                    match sealed(&d, commit.digest.as_str()) {
                        Ok(p) => serde_json::from_slice::<serde_json::Value>(&p).unwrap_or_default(),
                        Err(l) => {
                            let mut v = view(PayloadState::Present, &format!("retained, but {}", l.plain()));
                            v.encrypted = true;
                            v.locked = Some(l);
                            return Ok(v);
                        }
                    }
                } else {
                    d.clone()
                };
                let bytes = hex::decode(plain["data"].as_str().unwrap_or("")).unwrap_or_default();
                let ok = commitment(plain["salt"].as_str().unwrap_or(""), &bytes) == commit.digest;
                PayloadView {
                    state: PayloadState::Present,
                    bytes: Some(bytes),
                    view: None,
                    commitment_ok: Some(ok),
                    tombstoned,
                    note: if ok {
                        "matches the recorded commitment".into()
                    } else {
                        "DOES NOT match the recorded commitment".into()
                    },
                    encrypted,
                    locked: None,
                }
            }
            Some(d) if d["state"] == "redacted" => {
                let encrypted = d["v"] == 2;
                let text = if encrypted {
                    sealed(&d, &format!("redacted:{}", commit.digest.as_str()))
                        .map(|p| String::from_utf8_lossy(&p).into_owned())
                } else {
                    Ok(d["view"].as_str().unwrap_or("").to_string())
                };
                let mut v = view(PayloadState::Redacted, "only a redacted view remains; the original is destroyed");
                v.encrypted = encrypted;
                match text {
                    Ok(t) => v.view = Some(t),
                    Err(l) => {
                        v.note = format!("only a redacted view remains, and {}", l.plain());
                        v.locked = Some(l);
                    }
                }
                v
            }
            Some(d) if d["state"] == "not_retained" => view(
                PayloadState::Deleted,
                &format!("not kept: {}", d["reason"].as_str().unwrap_or("it could not be stored")),
            ),
            _ => view(
                PayloadState::Deleted,
                if tombstoned {
                    "deleted; a tombstone records it"
                } else {
                    "missing with no tombstone: the payload was lost or removed outside the ledger"
                },
            ),
        })
    }

    /// Delete a payload (`redacted_view` None) or replace it with a redacted
    /// view (stored encrypted too). The original is destroyed with its salt;
    /// the entry, its commitment and the chain are untouched. A tombstone entry
    /// records what is now unavailable, so nothing is rewritten silently.
    pub fn forget_payload(
        &self,
        access: &Access,
        tenant: &str,
        seq: u64,
        redacted_view: Option<&str>,
        reason: &str,
    ) -> Result<LedgerEntry> {
        access.allow(crate::access::Action::ForgetPayload, tenant)?;
        let scan = self.scan(tenant)?;
        let target = scan
            .entries
            .iter()
            .find(|e| e.seq == seq)
            .ok_or_else(|| EvidenceError::Invalid(format!("no entry {seq} for tenant {tenant}")))?
            .clone();
        let commit = target
            .payload
            .clone()
            .ok_or_else(|| EvidenceError::Invalid(format!("entry {seq} has no payload to delete")))?;
        let dir = self.tenant_dir(tenant)?;
        let f = Self::payload_file(&dir, seq);
        let state = if redacted_view.is_some() { "redacted" } else { "deleted" };
        match redacted_view {
            Some(v) => {
                let now = self.now();
                let doc = Vault::new(&self.root, &*self.store)
                    .seal_payload(
                        tenant,
                        &dir,
                        seq,
                        &format!("redacted:{}", commit.digest.as_str()),
                        v.as_bytes(),
                        now,
                        self.policy.data_key_rotate_days.map(|d| d * DAY_MS),
                    )
                    .map(|mut d| {
                        d["state"] = "redacted".into();
                        d
                    })?;
                write_atomic(&f, doc.to_string().as_bytes(), true)?
            }
            None => {
                let _ = std::fs::remove_file(&f);
            }
        }
        let body = serde_json::json!({
            "of_seq": seq, "of_hash": target.hash.as_str(), "commitment": commit.digest.as_str(), "state": state,
            "reason": reason,
            "effect": "the entry still verifies; a replay or claim that needed this payload is unverifiable and its claim is reduced",
        });
        let t = NewEntry::new(EvidenceKind::Tombstone, &format!("payload:{seq}"), "PayloadTombstone", body.to_string())
            .link(self.cite("tombstone_of", &target));
        self.append(tenant, t)
    }

    /// Crypto-shred every payload of a tenant: destroy its data keys (so
    /// copies of the payload files elsewhere cannot be opened either), delete
    /// the payload files and record one tombstone listing what went. Entries,
    /// commitments and the chain stay, and still verify.
    pub fn shred_tenant_payloads(&self, access: &Access, tenant: &str, reason: &str) -> Result<Option<LedgerEntry>> {
        access.allow(crate::access::Action::ForgetPayload, tenant)?;
        let dir = self.tenant_dir(tenant)?;
        let scan = self.scan(tenant)?;
        let seqs: Vec<u64> = scan
            .entries
            .iter()
            .filter(|e| e.payload.is_some() && Self::payload_file(&dir, e.seq).exists())
            .map(|e| e.seq)
            .collect();
        let deks: Vec<String> =
            Vault::deks(&dir).iter().filter_map(|d| d["dek"].as_str().map(str::to_string)).collect();
        if seqs.is_empty() && deks.is_empty() {
            return Ok(None);
        }
        for d in &deks {
            Vault::destroy_dek(&dir, d)?;
        }
        for s in &seqs {
            let _ = std::fs::remove_file(Self::payload_file(&dir, *s));
        }
        let body = serde_json::json!({"of_seqs": seqs, "data_keys": deks, "state": "deleted", "reason": reason,
            "effect": "the data keys were destroyed and the payload files deleted; copies kept elsewhere cannot be opened. The entries still verify; replays that needed these payloads are reduced"});
        let t = NewEntry::new(EvidenceKind::Tombstone, "payloads:all", "PayloadsShredded", body.to_string());
        self.append(tenant, t).map(Some)
    }

    /// Re-seal payloads written before encryption (version 1, in the clear)
    /// under the tenant's data key. The commitment and the chain are unchanged.
    pub fn seal_legacy_payloads(&self, tenant: &str) -> Result<usize> {
        let dir = self.tenant_dir(tenant)?;
        let scan = self.scan(tenant)?;
        let vault = Vault::new(&self.root, &*self.store);
        let rotate = self.policy.data_key_rotate_days.map(|d| d * DAY_MS);
        let mut n = 0;
        for e in scan.entries.iter().filter(|e| e.payload.is_some()) {
            let f = Self::payload_file(&dir, e.seq);
            let Some(d) = std::fs::read(&f).ok().and_then(|b| serde_json::from_slice::<serde_json::Value>(&b).ok())
            else {
                continue;
            };
            if d["v"] == 2 {
                continue;
            }
            let digest = e.payload.as_ref().map(|c| c.digest.as_str().to_string()).unwrap_or_default();
            let mut doc = match d["state"].as_str() {
                Some("present") => {
                    let plain = zeroize::Zeroizing::new(
                        serde_json::json!({"salt": d["salt"], "data": d["data"]}).to_string().into_bytes(),
                    );
                    vault.seal_payload(tenant, &dir, e.seq, &digest, &plain, self.now(), rotate)?
                }
                Some("redacted") => vault.seal_payload(
                    tenant,
                    &dir,
                    e.seq,
                    &format!("redacted:{digest}"),
                    d["view"].as_str().unwrap_or("").as_bytes(),
                    self.now(),
                    rotate,
                )?,
                _ => continue,
            };
            doc["state"] = d["state"].clone();
            write_atomic(&f, doc.to_string().as_bytes(), true)?;
            n += 1;
        }
        Ok(n)
    }
}

/// The entry on the last complete line of a segment's bytes; the highest
/// readable entry of the segment when that line does not decode.
fn last_entry(bytes: &[u8]) -> Option<LedgerEntry> {
    let end = bytes.iter().rposition(|b| *b == b'\n')?;
    let complete = &bytes[..end];
    let line = complete.split(|b| *b == b'\n').rev().find(|l| !l.iter().all(|b| b.is_ascii_whitespace()))?;
    LedgerEntry::decode(line)
        .ok()
        .or_else(|| complete.split(|b| *b == b'\n').filter_map(|l| LedgerEntry::decode(l).ok()).max_by_key(|e| e.seq))
}

/// The salted commitment of a payload: sha256(salt || bytes).
pub fn commitment(salt: &str, bytes: &[u8]) -> Digest {
    Digest::of(&[salt.as_bytes(), bytes].concat())
}
