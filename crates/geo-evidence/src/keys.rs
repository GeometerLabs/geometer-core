//! Signing keys and the key log.
//!
//! The current key's 32-byte seed is a file (mode 0600) next to the key log;
//! the key log is a hash-linked list of events (genesis, rotate, revoke,
//! recover) whose signatures the verifier checks. A key id is `key:` and the
//! sha256 of the public key.
//!
//! Custody is a local file: anyone who can read it can sign. Rotation limits
//! the damage; revocation (with `compromised`) distrusts what the key signed
//! unless a retained anchor pins it; a lost key is replaced by `recover`,
//! which nothing in the log vouches for, so trust in the new key comes from
//! anchors saved afterwards.
//!
//! Suites (C4, ADR-0038): a key belongs to one signature suite (`geo-ed25519/1`
//! unless the event names another, such as `geo-ml-dsa-65/1`), and there is a
//! current key per suite. A `profile` event makes the log require a signature
//! profile (classical, pq or hybrid) from its position on; it is signed by the
//! current key of every suite the old and the new profile require. Under a
//! profile, rotations and revocations are signed by keys covering its suites.
//! [`Keys::signing_key`] (and so a plain ed25519 sign) keeps meaning the
//! current ed25519 key. Re-signing an old record with a newer key does not
//! restore trust in it: the new signature carries the new key-log position
//! and time, not the old ones.

use crate::custody::{FileStore, SecretStore};
use crate::suite::SuiteSecret;
use crate::{Clock, EvidenceError, Result, random_hex};
use ed25519_dalek::SigningKey;
use geo_contracts::{Bytes, Canon, Id, KeyEvent, KeyEventKind, KeySig, SuiteSignature};
use geo_verify::suite::{ED25519, KEY_EVENT, KEYLOG};
use geo_verify::{KeyLog, check_key_log, key_event_hash, key_event_message, key_id_of};
use std::fs::OpenOptions;
use std::path::{Path, PathBuf};
use std::sync::Arc;

struct EventSpec<'a> {
    kind: KeyEventKind,
    key: &'a Id,
    public_key: Option<String>,
    target: Option<Id>,
    compromised: bool,
    note: &'a str,
    /// The suite of an introduced key (None: ed25519, written as before).
    suite: Option<&'a str>,
    profile: Option<&'a str>,
}

pub struct Keys {
    dir: PathBuf,
    store: Arc<dyn SecretStore>,
    clock: Clock,
}

/// A summary of one key for display.
#[derive(Debug, Clone)]
pub struct KeyInfo {
    pub id: String,
    pub public_key: String,
    pub introduced: u64,
    pub revoked: Option<(u64, bool)>,
    pub unchained: bool,
    pub has_secret: bool,
    pub current: bool,
    pub suite: String,
}

impl Keys {
    /// The key log under `root/keys` with its secrets in 0600 files there.
    pub fn open(root: &Path) -> Result<Keys> {
        let dir = root.join("keys");
        Self::open_with(root, Arc::new(FileStore::new(&dir)), Arc::new(crate::now_ms))
    }

    /// The key log under `root/keys` with its secrets in `store`.
    pub fn open_with(root: &Path, store: Arc<dyn SecretStore>, clock: Clock) -> Result<Keys> {
        let dir = root.join("keys");
        std::fs::create_dir_all(&dir)?;
        Ok(Keys { dir, store, clock })
    }

    /// Where the secrets are.
    pub fn store(&self) -> &Arc<dyn SecretStore> {
        &self.store
    }

    fn log_path(&self) -> PathBuf {
        self.dir.join("keylog.jsonl")
    }

    /// The custody name of a key's seed (the file name the seed always had).
    pub fn secret_name(id: &str) -> String {
        id.replace(':', "-")
    }

    /// Custody names of every key the log knows (for moving them to another store).
    pub fn secret_names(&self) -> Result<Vec<String>> {
        Ok(self.events()?.iter().map(|e| Self::secret_name(e.key.as_str())).collect())
    }

    fn lock(&self) -> Result<std::fs::File> {
        let f = OpenOptions::new().create(true).truncate(false).write(true).open(self.dir.join("keys.lock"))?;
        f.lock()?;
        Ok(f)
    }

    /// The events as stored (unverified).
    pub fn events(&self) -> Result<Vec<KeyEvent>> {
        let text = match std::fs::read_to_string(self.log_path()) {
            Ok(t) => t,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(vec![]),
            Err(e) => return Err(e.into()),
        };
        text.lines()
            .filter(|l| !l.trim().is_empty())
            .map(|l| KeyEvent::decode(l.as_bytes()).map_err(|e| EvidenceError::Invalid(format!("key log: {e}"))))
            .collect()
    }

    /// The verified state of the log.
    pub fn state(&self) -> Result<KeyLog> {
        Ok(check_key_log(&self.events()?))
    }

    fn append_event(&self, e: &KeyEvent) -> Result<()> {
        use std::io::Write;
        let mut f = OpenOptions::new().create(true).append(true).open(self.log_path())?;
        f.write_all(&e.encode())?;
        f.write_all(b"\n")?;
        f.sync_data()?;
        Ok(())
    }

    fn new_secret(&self) -> Result<(SigningKey, String, Id)> {
        let mut seed = [0u8; 32];
        getrandom::fill(&mut seed).map_err(|e| EvidenceError::Key(format!("no randomness: {e}")))?;
        let sk = SigningKey::from_bytes(&seed);
        let pk = hex::encode(sk.verifying_key().to_bytes());
        let id = key_id_of(&pk).map_err(EvidenceError::Key)?;
        let stored = self.store.put(&Self::secret_name(id.as_str()), &seed);
        zeroize::Zeroize::zeroize(&mut seed);
        stored?;
        Ok((sk, pk, id))
    }

    /// A new key of a suite: its seed goes to custody under the usual name.
    fn new_suite_secret(&self, suite_id: &str) -> Result<(SuiteSecret, String, Id)> {
        let seed = crate::suite::new_seed()?;
        let sk = SuiteSecret::from_seed(suite_id, &seed[..])?;
        let pk = sk.public_key();
        let id = geo_verify::suite::key_id(suite_id, &pk).map_err(EvidenceError::Key)?;
        self.store.put(&Self::secret_name(id.as_str()), &seed[..])?;
        Ok((sk, hex::encode(pk), id))
    }

    fn load_secret(&self, id: &str) -> Option<SigningKey> {
        let s = self.store.get(&Self::secret_name(id)).ok()??;
        let b: [u8; 32] = s.bytes().try_into().ok()?;
        let sk = SigningKey::from_bytes(&b);
        // A file that does not hold the key it is named for is not that key.
        (key_id_of(&hex::encode(sk.verifying_key().to_bytes())).ok()?.as_str() == id).then_some(sk)
    }

    /// The secret of a key of any suite, when this machine holds it.
    fn load_suite_secret(&self, id: &str, suite_id: &str) -> Option<SuiteSecret> {
        let s = self.store.get(&Self::secret_name(id)).ok()??;
        let sk = SuiteSecret::from_seed(suite_id, s.bytes()).ok()?;
        (geo_verify::suite::key_id(suite_id, &sk.public_key()).ok()?.as_str() == id).then_some(sk)
    }

    fn make_event(
        &self,
        prev: Option<&KeyEvent>,
        spec: EventSpec<'_>,
        signers: &[(&Id, &SuiteSecret)],
    ) -> Result<KeyEvent> {
        let mut e = KeyEvent {
            v: 1,
            seq: prev.map_or(1, |p| p.seq + 1),
            prev: prev.map(|p| p.hash.clone()),
            kind: spec.kind,
            key: spec.key.clone(),
            public_key: spec.public_key,
            target: spec.target,
            compromised: spec.compromised,
            at_ms: (self.clock)(),
            note: spec.note.into(),
            sigs: vec![],
            hash: key_event_hash_placeholder(),
            suite: spec.suite.filter(|s| *s != ED25519).map(|s| Id::new(s).expect("suite id")),
            profile: spec.profile.map(|p| Id::new(p).expect("profile id")),
        };
        e.hash = key_event_hash(&e);
        let msg = key_event_message(&e);
        let mut sigs = vec![];
        for (id, sk) in signers {
            // An ed25519 key signs the original key-event message; another suite signs its suite input.
            let m = if sk.suite() == ED25519 {
                msg.clone()
            } else {
                geo_verify::suite::signature_input(KEY_EVENT, &e.hash, KEYLOG, sk.suite(), id)
            };
            sigs.push(KeySig { key: (*id).clone(), sig: hex::encode(sk.sign(&m)?) });
        }
        e.sigs = sigs;
        Ok(e)
    }

    /// The current ed25519 signing key, created (with its genesis event) on
    /// first use. Fails when its secret is gone: see [`Keys::recover`].
    pub fn signing_key(&self) -> Result<(SigningKey, Id)> {
        let _l = self.lock()?;
        let events = self.events()?;
        if events.is_empty() {
            let (sk, pk, id) = self.new_secret()?;
            let me = SuiteSecret::Ed25519(sk.clone());
            let e = self.make_event(
                None,
                EventSpec {
                    kind: KeyEventKind::Genesis,
                    key: &id,
                    public_key: Some(pk),
                    target: None,
                    compromised: false,
                    note: "first key",
                    suite: None,
                    profile: None,
                },
                &[(&id, &me)],
            )?;
            self.append_event(&e)?;
            return Ok((sk, id));
        }
        let log = check_key_log(&events);
        if let Some(p) = log.problems.first() {
            return Err(EvidenceError::Key(format!("the key log is damaged: {}", p.detail)));
        }
        let current = current_key_of(&events, &log, ED25519).ok_or_else(|| {
            EvidenceError::Key("every key is revoked: create a new one with `geo prove keys rotate`".into())
        })?;
        match self.load_secret(current.as_str()) {
            Some(sk) => Ok((sk, current)),
            None => Err(EvidenceError::Key(format!(
                "the signing key {current} is missing from this machine: run `geo prove keys recover` (checkpoints signed by it stay valid; trust in the new key comes from an anchor you save afterwards)"
            ))),
        }
    }

    /// The current key of every suite whose secret this machine holds.
    fn current_secrets(&self, events: &[KeyEvent], log: &KeyLog) -> Vec<(Id, SuiteSecret)> {
        geo_verify::suite::SUITES
            .iter()
            .filter_map(|s| {
                let id = current_key_of(events, log, s.id)?;
                let sk = self.load_suite_secret(id.as_str(), s.id)?;
                Some((id, sk))
            })
            .collect()
    }

    fn checked(&self) -> Result<(Vec<KeyEvent>, KeyLog)> {
        let events = self.events()?;
        let log = check_key_log(&events);
        if let Some(p) = log.problems.first() {
            return Err(EvidenceError::Key(format!("the key log is damaged: {}", p.detail)));
        }
        Ok((events, log))
    }

    fn cover(signers: &[(Id, SuiteSecret)], need: &[&str], what: &str) -> Result<()> {
        for n in need {
            if !signers.iter().any(|(_, k)| k.suite() == *n) {
                return Err(EvidenceError::Key(format!(
                    "{what} must be signed by a {} key (the profile requires it), and none is on this machine",
                    crate::suite::algorithm(n)
                )));
            }
        }
        Ok(())
    }

    /// The profile the key log requires now (classical when none was set).
    pub fn profile(&self) -> Result<String> {
        let (events, log) = self.checked()?;
        Ok(geo_verify::suite::profile_at(&log, events.len() as u64).to_string())
    }

    /// Replace the current ed25519 key with a new one. The event is signed by
    /// the outgoing key, the new key and, under a stronger profile, the current
    /// key of every other suite it requires.
    pub fn rotate(&self, note: &str) -> Result<Id> {
        self.rotate_suite(ED25519, note)
    }

    /// Add a new current key of a suite (replacing the previous one of that
    /// suite, if any), signed by every current key this machine holds.
    pub fn rotate_suite(&self, suite_id: &str, note: &str) -> Result<Id> {
        crate::suite::suite(suite_id)
            .ok_or_else(|| EvidenceError::Key(format!("unsupported signature suite {suite_id}")))?;
        if suite_id == ED25519 || self.is_empty()? {
            // The outgoing ed25519 key must be here (as before), and a first key is made on first use.
            self.signing_key()?;
        }
        let _l = self.lock()?;
        let (events, log) = self.checked()?;
        let signers = self.current_secrets(&events, &log);
        if signers.is_empty() {
            return Err(EvidenceError::Key("no current key is on this machine: run `geo prove keys recover`".into()));
        }
        let need = geo_verify::suite::profile_suites(geo_verify::suite::profile_at(&log, events.len() as u64))
            .unwrap_or_default();
        Self::cover(&signers, need, "a rotation")?;
        let (new, pk, new_id) = self.new_suite_secret(suite_id)?;
        let mut all: Vec<(&Id, &SuiteSecret)> = signers.iter().map(|(i, k)| (i, k)).collect();
        all.push((&new_id, &new));
        let e = self.make_event(
            events.last(),
            EventSpec {
                kind: KeyEventKind::Rotate,
                key: &new_id,
                public_key: Some(pk),
                target: None,
                compromised: false,
                note,
                suite: Some(suite_id),
                profile: None,
            },
            &all,
        )?;
        self.append_event(&e)?;
        Ok(new_id)
    }

    /// Revoke a key. Other active keys must sign (covering the profile's
    /// suites): rotate first to revoke a current key. `compromised` also
    /// distrusts everything the key signed that no retained anchor pins.
    pub fn revoke(&self, target: &str, compromised: bool, note: &str) -> Result<()> {
        let _l = self.lock()?;
        let (events, log) = self.checked()?;
        let target_id = Id::new(target).map_err(|e| EvidenceError::Key(e.to_string()))?;
        if !log.keys.contains_key(target) {
            return Err(EvidenceError::Key(format!("no key {target}")));
        }
        let signers: Vec<(Id, SuiteSecret)> = log
            .keys
            .iter()
            .filter(|(k, st)| st.revoked.is_none() && k.as_str() != target)
            .filter_map(|(k, st)| Some((Id::new(k.as_str()).ok()?, self.load_suite_secret(k, &st.suite)?)))
            .collect();
        if signers.is_empty() {
            return Err(EvidenceError::Key(
                "another active key must sign a revocation: run `geo prove keys rotate` first".into(),
            ));
        }
        let need = geo_verify::suite::profile_suites(geo_verify::suite::profile_at(&log, events.len() as u64))
            .unwrap_or_default();
        Self::cover(&signers, need, "a revocation")?;
        let all: Vec<(&Id, &SuiteSecret)> = signers.iter().map(|(i, k)| (i, k)).collect();
        let e = self.make_event(
            events.last(),
            EventSpec {
                kind: KeyEventKind::Revoke,
                key: &target_id,
                public_key: None,
                target: Some(target_id.clone()),
                compromised,
                note,
                suite: None,
                profile: None,
            },
            &all,
        )?;
        self.append_event(&e)
    }

    /// Start a new ed25519 key after the current one was lost. Signed only by itself.
    pub fn recover(&self, note: &str) -> Result<Id> {
        self.recover_suite(ED25519, note)
    }

    /// Start a new key of a suite after its current key was lost. Signed only
    /// by itself: nothing in the log vouches for it, and the verifier says so.
    pub fn recover_suite(&self, suite_id: &str, note: &str) -> Result<Id> {
        let _l = self.lock()?;
        let events = self.events()?;
        let (sk, pk, id) = self.new_suite_secret(suite_id)?;
        let e = self.make_event(
            events.last(),
            EventSpec {
                kind: KeyEventKind::Recover,
                key: &id,
                public_key: Some(pk),
                target: None,
                compromised: false,
                note,
                suite: Some(suite_id),
                profile: None,
            },
            &[(&id, &sk)],
        )?;
        self.append_event(&e)?;
        Ok(id)
    }

    /// Require a signature profile from now on (`classical`, `pq`, `hybrid`).
    /// A key of every suite the new profile needs is made first when missing;
    /// the profile event is signed under both the profile in force and the new
    /// one, so a weaker key alone can never move the log back.
    pub fn set_profile(&self, profile: &str, note: &str) -> Result<String> {
        let p = crate::suite::profile_named(profile)
            .ok_or_else(|| EvidenceError::Key(format!("unknown profile {profile}: use classical, pq or hybrid")))?;
        if self.is_empty()? {
            self.signing_key()?;
        }
        let need = crate::suite::profile_suites(p).unwrap_or_default();
        for s in need {
            let (events, log) = self.checked()?;
            if !self.current_secrets(&events, &log).iter().any(|(_, k)| k.suite() == *s) {
                self.rotate_suite(s, &format!("first {} key, for {p}", crate::suite::algorithm(s)))?;
            }
        }
        let _l = self.lock()?;
        let (events, log) = self.checked()?;
        let in_force = geo_verify::suite::profile_at(&log, events.len() as u64).to_string();
        if in_force == p {
            return Ok(p.to_string());
        }
        let signers = self.current_secrets(&events, &log);
        Self::cover(&signers, crate::suite::profile_suites(&in_force).unwrap_or_default(), "a profile change")?;
        Self::cover(&signers, need, "a profile change")?;
        let key = signers[0].0.clone();
        let all: Vec<(&Id, &SuiteSecret)> = signers.iter().map(|(i, k)| (i, k)).collect();
        let e = self.make_event(
            events.last(),
            EventSpec {
                kind: KeyEventKind::Profile,
                key: &key,
                public_key: None,
                target: None,
                compromised: false,
                note,
                suite: None,
                profile: Some(p),
            },
            &all,
        )?;
        self.append_event(&e)?;
        Ok(p.to_string())
    }

    /// Sign one record under each of `suites` with that suite's current key.
    /// `message` builds the domain-separated bytes for (suite, algorithm, key),
    /// so the record type decides what each signature binds (a checkpoint, an
    /// assessment's signature input). One entry per suite, in order.
    pub fn sign_suites(
        &self,
        suites: &[&str],
        message: impl Fn(&str, &str, &Id) -> Vec<u8>,
    ) -> Result<Vec<SuiteSignature>> {
        let (events, log) = self.checked()?;
        let keys = self.current_secrets(&events, &log);
        suites
            .iter()
            .map(|s| {
                let (id, sk) = keys.iter().find(|(_, k)| k.suite() == *s).ok_or_else(|| {
                    EvidenceError::Key(format!(
                        "no current {} key is on this machine to sign with",
                        crate::suite::algorithm(s)
                    ))
                })?;
                let alg = crate::suite::algorithm(s);
                Ok(SuiteSignature {
                    suite: Id::new(*s).map_err(|e| EvidenceError::Key(e.to_string()))?,
                    algorithm: Id::new(alg).map_err(|e| EvidenceError::Key(e.to_string()))?,
                    key: id.clone(),
                    signature: Bytes(sk.sign(&message(s, alg, id))?),
                })
            })
            .collect()
    }

    /// Every key with its state.
    pub fn list(&self) -> Result<Vec<KeyInfo>> {
        let events = self.events()?;
        let log = check_key_log(&events);
        Ok(log
            .keys
            .iter()
            .map(|(id, s)| KeyInfo {
                id: id.clone(),
                public_key: s.public_key.clone(),
                introduced: s.introduced,
                revoked: s.revoked,
                unchained: s.unchained,
                has_secret: matches!(self.store.get(&Self::secret_name(id)), Ok(Some(_))),
                current: current_key_of(&events, &log, &s.suite).is_some_and(|c| c.as_str() == id),
                suite: s.suite.clone(),
            })
            .collect())
    }

    /// Sign `message` with the current key (created on first use): its id and
    /// the raw 64-byte ed25519 signature. Used by assessment certificates
    /// (ADR-0046), which bind their own domain-separated message; the key
    /// itself never leaves this module.
    pub fn sign(&self, message: &[u8]) -> Result<(Id, Vec<u8>)> {
        use ed25519_dalek::Signer as _;
        let (sk, id) = self.signing_key()?;
        Ok((id, sk.sign(message).to_bytes().to_vec()))
    }

    /// Public key of a key id.
    pub fn public_key(&self, id: &str) -> Result<String> {
        self.state()?
            .keys
            .get(id)
            .map(|k| k.public_key.clone())
            .ok_or_else(|| EvidenceError::Key(format!("no key {id}")))
    }

    /// The current key when it is older than `after_ms` (a scheduled rotation
    /// is due), with its age.
    pub fn rotation_due(&self, after_ms: u64) -> Result<Option<(Id, u64)>> {
        Ok(self.rotations_due(after_ms)?.into_iter().find(|(s, _, _)| s == ED25519).map(|(_, i, a)| (i, a)))
    }

    /// Every suite whose current key is older than `after_ms`: (suite, key, age).
    pub fn rotations_due(&self, after_ms: u64) -> Result<Vec<(String, Id, u64)>> {
        let events = self.events()?;
        let log = check_key_log(&events);
        let mut out = vec![];
        for s in geo_verify::suite::SUITES {
            let Some(cur) = current_key_of(&events, &log, s.id) else { continue };
            let since = events.iter().rev().find(|e| e.key == cur && e.public_key.is_some()).map_or(0, |e| e.at_ms);
            let age = (self.clock)().saturating_sub(since);
            if age >= after_ms {
                out.push((s.id.to_string(), cur, age));
            }
        }
        Ok(out)
    }

    pub fn len(&self) -> Result<u64> {
        Ok(self.events()?.len() as u64)
    }

    pub fn is_empty(&self) -> Result<bool> {
        Ok(self.len()? == 0)
    }

    /// A random id fragment for tests and temporary names.
    pub fn nonce() -> Result<String> {
        random_hex(4)
    }
}

fn key_event_hash_placeholder() -> geo_contracts::Digest {
    geo_contracts::Digest::parse(&format!("sha256:{}", "0".repeat(64))).expect("valid digest")
}

/// The latest introduced key of a suite that is not revoked.
fn current_key_of(events: &[KeyEvent], log: &KeyLog, suite_id: &str) -> Option<Id> {
    events
        .iter()
        .rev()
        .filter(|e| matches!(e.kind, KeyEventKind::Genesis | KeyEventKind::Rotate | KeyEventKind::Recover))
        .find(|e| log.keys.get(e.key.as_str()).is_some_and(|k| k.revoked.is_none() && k.suite == suite_id))
        .map(|e| e.key.clone())
}
