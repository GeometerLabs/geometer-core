//! Generators for `Binding::Generated` (architecture §8: boundary and
//! state-dependent inputs). Deterministic: the same generator, parameters and
//! seed key give the same value, so a recipe repeats; a different seed (a
//! different trial) gives fresh identities.
//!
//!   fresh             prefix            -> "<prefix>-<8 hex>" unique per key
//!   choice            values, [index]   -> one of values (index or seeded)
//!   int_boundary      min, max, pick    -> min | above_min | below_max | max
//!   decimal_boundary  threshold, [step], pick -> below | at | above (exact text)

use anyhow::{Context, Result, bail};
use geo_contracts::Value;
use sha2::{Digest, Sha256};
use std::collections::BTreeMap;

pub const GENERATORS: &[&str] = &["fresh", "choice", "int_boundary", "decimal_boundary"];

fn h(key: &str) -> [u8; 32] {
    Sha256::digest(key.as_bytes()).into()
}

fn text(p: &BTreeMap<String, Value>, k: &str) -> Option<String> {
    match p.get(k)? {
        Value::Str(s) | Value::Dec(s) | Value::Int(s) => Some(s.clone()),
        _ => None,
    }
}

/// Decimal text to (scaled integer, scale).
fn dec(s: &str) -> Option<(i128, u32)> {
    let s = s.trim();
    let (neg, s) = s.strip_prefix('-').map_or((false, s), |r| (true, r));
    let (i, f) = s.split_once('.').unwrap_or((s, ""));
    if i.is_empty() || !i.bytes().all(|b| b.is_ascii_digit()) || !f.bytes().all(|b| b.is_ascii_digit()) {
        return None;
    }
    let n: i128 = format!("{i}{f}").parse().ok()?;
    Some((if neg { -n } else { n }, f.len() as u32))
}

fn show(n: i128, scale: u32) -> String {
    if scale == 0 {
        return n.to_string();
    }
    let neg = n < 0;
    let a = n.unsigned_abs().to_string();
    let a = format!("{a:0>width$}", width = scale as usize + 1);
    let (i, f) = a.split_at(a.len() - scale as usize);
    format!("{}{i}.{f}", if neg { "-" } else { "" })
}

/// `a + k*b` on decimal text, at the larger scale.
pub fn dec_step(a: &str, b: &str, k: i128) -> Option<String> {
    let ((x, sx), (y, sy)) = (dec(a)?, dec(b)?);
    let s = sx.max(sy);
    let x = x * 10i128.pow(s - sx);
    let y = y * 10i128.pow(s - sy);
    Some(show(x + k * y, s))
}

pub fn generate(generator: &str, p: &BTreeMap<String, Value>, key: &str) -> Result<Value> {
    Ok(match generator {
        "fresh" => {
            let prefix = text(p, "prefix").unwrap_or_else(|| "id".into());
            Value::Str(format!("{prefix}-{}", &hex::encode(h(key))[..8]))
        }
        "choice" => {
            let Some(Value::List(vs)) = p.get("values") else { bail!("choice needs values") };
            if vs.is_empty() {
                bail!("choice needs at least one value");
            }
            let i = match p.get("index").and_then(|v| v.as_i128()) {
                Some(i) => i as usize,
                None => h(key)[0] as usize,
            };
            vs[i % vs.len()].clone()
        }
        "int_boundary" => {
            let min = p.get("min").and_then(|v| v.as_i128()).context("int_boundary needs min")?;
            let max = p.get("max").and_then(|v| v.as_i128()).context("int_boundary needs max")?;
            if min > max {
                bail!("int_boundary: min {min} > max {max}");
            }
            let n = match text(p, "pick").as_deref().unwrap_or("min") {
                "min" => min,
                "above_min" => (min + 1).min(max),
                "below_max" => (max - 1).max(min),
                "max" => max,
                other => bail!("int_boundary: unknown pick {other}"),
            };
            Value::int(n)
        }
        "decimal_boundary" => {
            let t = text(p, "threshold").context("decimal_boundary needs threshold")?;
            let step = text(p, "step").unwrap_or_else(|| "0.01".into());
            let k = match text(p, "pick").as_deref().unwrap_or("at") {
                "below" => -1,
                "at" => 0,
                "above" => 1,
                other => bail!("decimal_boundary: unknown pick {other}"),
            };
            Value::Dec(dec_step(&t, &step, k).with_context(|| format!("decimal_boundary: {t} / {step}"))?)
        }
        other => bail!("unknown generator {other} (known: {})", GENERATORS.join(", ")),
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn p(kv: &[(&str, Value)]) -> BTreeMap<String, Value> {
        kv.iter().map(|(k, v)| (k.to_string(), v.clone())).collect()
    }

    #[test]
    fn decimal_boundaries_are_exact() {
        let at = |pick: &str| {
            generate(
                "decimal_boundary",
                &p(&[("threshold", Value::Dec("50.00".into())), ("pick", Value::str(pick))]),
                "k",
            )
            .unwrap()
        };
        assert_eq!(at("below"), Value::Dec("49.99".into()));
        assert_eq!(at("at"), Value::Dec("50.00".into()));
        assert_eq!(at("above"), Value::Dec("50.01".into()));
        assert_eq!(dec_step("0.00", "0.01", -1).unwrap(), "-0.01");
        assert_eq!(dec_step("5", "0.5", 1).unwrap(), "5.5");
    }

    #[test]
    fn fresh_ids_repeat_per_seed_and_differ_across_seeds() {
        let f = |k: &str| generate("fresh", &p(&[("prefix", Value::str("rr"))]), k).unwrap();
        assert_eq!(f("t1/n.x"), f("t1/n.x"));
        assert_ne!(f("t1/n.x"), f("t2/n.x"));
        assert!(matches!(f("a"), Value::Str(s) if s.starts_with("rr-") && s.len() == 11));
    }

    #[test]
    fn int_boundaries_and_unknown_generators() {
        let g = |pick: &str| {
            generate(
                "int_boundary",
                &p(&[("min", Value::int(1)), ("max", Value::int(5)), ("pick", Value::str(pick))]),
                "",
            )
            .unwrap()
        };
        assert_eq!([g("min"), g("above_min"), g("below_max"), g("max")], [1, 2, 4, 5].map(Value::int));
        assert!(generate("faker", &p(&[]), "").is_err());
        assert!(generate("int_boundary", &p(&[("min", Value::int(3)), ("max", Value::int(1))]), "").is_err());
    }
}
