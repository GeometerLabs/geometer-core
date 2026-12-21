//! Prices (R18). Integers only: USD micros (millionths of a dollar) per million tokens,
//! per direction. Sources, first found wins: the caller's [`crate::Hosted::pricing`],
//! `GEO_MODEL_PRICING=<input>,<output>`, `<home>/model-pricing.json` (a map from
//! `<host>/<model>` to a [`Pricing`]), and the gateway's `GET <base>/models`, whose
//! contract is Explanation section 32 (ADR-0032): `data[]` entries carry
//! `"pricing": {"currency": "USD", "prompt_usd_per_million_tokens": x,
//! "completion_usd_per_million_tokens": y}` and `"max_tokens_cap"`; the client converts
//! USD per million tokens to micro-USD per million tokens, refuses another currency and
//! never asks for more than the cap. A local server costs nothing; any other backend
//! with no price is [`Price::Unknown`].

use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

/// A model's price per million tokens, in millionths of a US dollar.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Pricing {
    pub input_usd_micros_per_mtok: u64,
    pub output_usd_micros_per_mtok: u64,
}

/// What a call costs, as far as is known.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Price {
    /// Nothing is billed (a local model, the scripted stand-in).
    Free,
    PerMtok {
        input: u64,
        output: u64,
    },
    /// Billed by the provider at a price Geometer does not know.
    Unknown,
}

/// `<home>/model-pricing.json`.
pub fn file(home: &Path) -> PathBuf {
    home.join("model-pricing.json")
}

fn key(host: &str, model: &str) -> String {
    format!("{}/{model}", host.to_ascii_lowercase())
}

fn read(home: &Path) -> BTreeMap<String, Pricing> {
    std::fs::read(file(home)).ok().and_then(|b| serde_json::from_slice(&b).ok()).unwrap_or_default()
}

/// Record a model's price (from the provider's price list).
pub fn set(home: &Path, host: &str, model: &str, p: Pricing) -> Result<(), String> {
    let mut m = read(home);
    m.insert(key(host, model), p);
    std::fs::create_dir_all(home).map_err(|e| e.to_string())?;
    std::fs::write(file(home), serde_json::to_vec_pretty(&m).map_err(|e| e.to_string())?).map_err(|e| e.to_string())
}

/// The configured price for a model at a host: the environment, then the home's file.
pub fn configured(home: Option<&Path>, host: &str, model: &str) -> Option<Pricing> {
    if let Ok(v) = std::env::var("GEO_MODEL_PRICING")
        && let Some((i, o)) = v.split_once(',')
        && let (Ok(input), Ok(output)) = (i.trim().parse(), o.trim().parse())
    {
        return Some(Pricing { input_usd_micros_per_mtok: input, output_usd_micros_per_mtok: output });
    }
    home.and_then(|h| read(h).get(&key(host, model)).copied())
}
