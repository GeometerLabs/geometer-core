//! Signature suites, signing side (plan 10.4, ADR-0038). The suites, profiles,
//! signature inputs and verification are defined once in
//! [`geo_verify::suite`]; this module makes keys and signatures for them.
//!
//! - A key's secret is a 32-byte seed in custody (the same store and naming as
//!   before): an ed25519 secret key, or the FIPS 204 `xi` seed of an
//!   ML-DSA-65 key pair (KeyGen_internal), so nothing larger is stored.
//! - ML-DSA signing is the hedged (randomized) variant of FIPS 204 ML-DSA.Sign,
//!   with fresh randomness from the operating system for each signature and
//!   the suite's empty context string.
//! - [`sign_suites`](crate::keys::Keys::sign_suites) is the entry point for any
//!   signed record (ledger checkpoints, the assessment signature list): the
//!   caller builds the domain-separated message for each suite, key and
//!   algorithm, and gets one signature entry per suite.

use crate::{EvidenceError, Result};
use geo_verify::suite::{ED25519, ML_DSA_65, ML_DSA_CONTEXT};

pub use geo_verify::suite::{CLASSICAL, HYBRID, PQ, Policy, profile_named, profile_suites, suite};

/// A secret signing key of one suite.
#[allow(clippy::large_enum_variant)] // short-lived, one per signer; boxing the ed25519 key buys nothing
pub enum SuiteSecret {
    Ed25519(ed25519_dalek::SigningKey),
    MlDsa65(Box<ml_dsa::SigningKey<ml_dsa::MlDsa65>>),
}

impl SuiteSecret {
    /// The key for a seed under a suite.
    pub fn from_seed(suite_id: &str, seed: &[u8]) -> Result<SuiteSecret> {
        let seed: [u8; 32] = seed.try_into().map_err(|_| EvidenceError::Key("a signing seed is 32 bytes".into()))?;
        match suite_id {
            ED25519 => Ok(SuiteSecret::Ed25519(ed25519_dalek::SigningKey::from_bytes(&seed))),
            ML_DSA_65 => {
                Ok(SuiteSecret::MlDsa65(Box::new(ml_dsa::SigningKey::<ml_dsa::MlDsa65>::from_seed(&seed.into()))))
            }
            other => Err(EvidenceError::Key(format!("unsupported signature suite {other}"))),
        }
    }

    pub fn suite(&self) -> &'static str {
        match self {
            SuiteSecret::Ed25519(_) => ED25519,
            SuiteSecret::MlDsa65(_) => ML_DSA_65,
        }
    }

    pub fn public_key(&self) -> Vec<u8> {
        match self {
            SuiteSecret::Ed25519(k) => k.verifying_key().to_bytes().to_vec(),
            SuiteSecret::MlDsa65(k) => {
                use ml_dsa::signature::Keypair;
                k.verifying_key().encode().to_vec()
            }
        }
    }

    /// Sign raw message bytes under this key's suite.
    pub fn sign(&self, message: &[u8]) -> Result<Vec<u8>> {
        match self {
            SuiteSecret::Ed25519(k) => {
                use ed25519_dalek::Signer;
                Ok(k.sign(message).to_bytes().to_vec())
            }
            SuiteSecret::MlDsa65(k) => k
                .expanded_key()
                .sign_randomized(message, ML_DSA_CONTEXT, &mut getrandom04::SysRng)
                .map(|s| s.encode().to_vec())
                .map_err(|_| EvidenceError::Key("ML-DSA-65 signing failed (no randomness?)".into())),
        }
    }
}

/// A fresh seed from the operating system.
pub fn new_seed() -> Result<zeroize::Zeroizing<[u8; 32]>> {
    let mut s = zeroize::Zeroizing::new([0u8; 32]);
    getrandom::fill(&mut s[..]).map_err(|e| EvidenceError::Key(format!("no randomness: {e}")))?;
    Ok(s)
}

/// The algorithm name of a suite.
pub fn algorithm(suite_id: &str) -> &'static str {
    suite(suite_id).map_or("unknown", |s| s.algorithm)
}
