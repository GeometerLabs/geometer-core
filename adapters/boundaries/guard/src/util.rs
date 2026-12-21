//! Small shared helpers: clock, randomness, hashing, HMAC, argument redaction
//! and decimal amounts.

use geo_contracts::{Id, Value};
use sha2::{Digest as _, Sha256};
use std::collections::BTreeMap;
use std::sync::Arc;

/// Milliseconds since the Unix epoch. Injectable so expiry is testable.
pub type Clock = Arc<dyn Fn() -> u64 + Send + Sync>;

pub fn system_clock() -> Clock {
    Arc::new(|| std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map_or(0, |d| d.as_millis() as u64))
}

/// `n` random bytes as hex (from the operating system).
pub fn random_hex(n: usize) -> String {
    use std::io::Read;
    let mut b = vec![0u8; n];
    if std::fs::File::open("/dev/urandom").and_then(|mut f| f.read_exact(&mut b)).is_err() {
        // No OS randomness: fall back to a hash of clocks and addresses. Ids are
        // unique, not secret; credentials are only issued when /dev/urandom works.
        let seed = format!("{:?}{}{:p}", std::time::SystemTime::now(), std::process::id(), &b);
        return hex::encode(&Sha256::digest(seed.as_bytes())[..n.min(32)]);
    }
    hex::encode(b)
}

/// Fresh credential material for an agent or an admin (128 bits from the OS).
pub fn issue_token() -> Result<String, String> {
    use std::io::Read;
    let mut b = [0u8; 16];
    std::fs::File::open("/dev/urandom")
        .and_then(|mut f| f.read_exact(&mut b))
        .map_err(|e| format!("no operating-system randomness: {e}"))?;
    Ok(format!("gg_{}", hex::encode(b)))
}

pub fn sha256_hex(s: &str) -> String {
    hex::encode(Sha256::digest(s.as_bytes()))
}

pub fn id(s: impl Into<String>) -> Id {
    let s: String = s.into();
    Id::new(s.clone()).unwrap_or_else(|_| {
        let clean: String = s
            .chars()
            .map(|c| if c.is_ascii_alphanumeric() || "._:/@+-".contains(c) { c } else { '-' })
            .take(190)
            .collect();
        Id::new(if clean.is_empty() || !clean.starts_with(|c: char| c.is_ascii_alphanumeric()) {
            format!("x{clean}")
        } else {
            clean
        })
        .expect("cleaned id is valid")
    })
}

/// Constant-time equality of two hex strings.
pub fn ct_eq(a: &str, b: &str) -> bool {
    let (a, b) = (a.as_bytes(), b.as_bytes());
    if a.len() != b.len() {
        return false;
    }
    a.iter().zip(b).fold(0u8, |d, (x, y)| d | (x ^ y)) == 0
}

/// HMAC-SHA256 (RFC 2104) as hex.
pub fn hmac_sha256_hex(key: &[u8], msg: &[u8]) -> String {
    let mut k = if key.len() > 64 { Sha256::digest(key).to_vec() } else { key.to_vec() };
    k.resize(64, 0);
    let ipad: Vec<u8> = k.iter().map(|b| b ^ 0x36).collect();
    let opad: Vec<u8> = k.iter().map(|b| b ^ 0x5c).collect();
    let mut inner = Sha256::new();
    inner.update(&ipad);
    inner.update(msg);
    let mut outer = Sha256::new();
    outer.update(&opad);
    outer.update(inner.finalize());
    hex::encode(outer.finalize())
}

/// A redacted copy of call arguments: credential-like names and values are
/// replaced, everything else is kept exactly (the digest covers the raw call).
pub fn redact_args(args: &BTreeMap<String, Value>) -> BTreeMap<String, Value> {
    args.iter()
        .map(|(k, v)| {
            let secret = geo_contracts::redact::is_secret_key(k)
                || matches!(v, Value::Str(s) if geo_contracts::redact::looks_like_credential(s));
            (k.clone(), if secret { Value::Str("[redacted]".into()) } else { redact_value(v) })
        })
        .collect()
}

fn redact_value(v: &Value) -> Value {
    match v {
        Value::Map(m) => Value::Map(redact_args(m)),
        Value::List(xs) => Value::List(xs.iter().map(redact_value).collect()),
        Value::Str(s) if geo_contracts::redact::looks_like_credential(s) => Value::Str("[redacted]".into()),
        other => other.clone(),
    }
}

/// Exact decimal text (or integer text) in integer millionths.
pub fn micros_text(s: &str) -> Option<i128> {
    let (i, f) = s.split_once('.').unwrap_or((s, ""));
    if f.len() > 6 || !f.bytes().all(|b| b.is_ascii_digit()) {
        return None;
    }
    let neg = i.starts_with('-');
    let ip: i128 = i.trim_start_matches('-').parse().ok()?;
    let fp: i128 = if f.is_empty() { 0 } else { format!("{f:0<6}").parse().ok()? };
    let v = ip.checked_mul(1_000_000)?.checked_add(fp)?;
    Some(if neg { -v } else { v })
}

pub fn micros(v: &Value) -> Option<i128> {
    match v {
        Value::Int(s) | Value::Dec(s) | Value::Str(s) => micros_text(s),
        _ => None,
    }
}

/// Text of a scalar argument for a scope key.
pub fn scalar_text(v: &Value) -> Option<String> {
    match v {
        Value::Str(s) | Value::Int(s) | Value::Dec(s) => Some(s.clone()),
        Value::Bool(b) => Some(b.to_string()),
        _ => None,
    }
}

/// Milliseconds since the epoch of an HTTP date (RFC 9110 IMF-fixdate, for example
/// `Sun, 06 Nov 1994 08:49:37 GMT`). Other formats are not read.
pub fn http_date_ms(s: &str) -> Option<u64> {
    let p: Vec<&str> = s.split_whitespace().collect();
    if p.len() != 6 || p[5] != "GMT" {
        return None;
    }
    let day: u64 = p[1].parse().ok()?;
    let month = ["Jan", "Feb", "Mar", "Apr", "May", "Jun", "Jul", "Aug", "Sep", "Oct", "Nov", "Dec"]
        .iter()
        .position(|m| *m == p[2])? as u64
        + 1;
    let year: i64 = p[3].parse().ok()?;
    let hms: Vec<u64> = p[4].split(':').filter_map(|x| x.parse().ok()).collect();
    if hms.len() != 3 || !(1..=31).contains(&day) || hms[0] > 23 || hms[1] > 59 || hms[2] > 60 {
        return None;
    }
    // Days from the civil date (Howard Hinnant's algorithm).
    let (y, m) = if month <= 2 { (year - 1, month + 9) } else { (year, month - 3) };
    let era = y.div_euclid(400);
    let yoe = y - era * 400;
    let doy = (153 * m as i64 + 2) / 5 + day as i64 - 1;
    let doe = yoe * 365 + yoe / 4 - yoe / 100 + doy;
    let days = era * 146_097 + doe - 719_468;
    let secs = days * 86_400 + (hms[0] * 3600 + hms[1] * 60 + hms[2]) as i64;
    u64::try_from(secs).ok().map(|s| s * 1000)
}

/// An HTTP date for a time in milliseconds (the inverse of [`http_date_ms`]).
pub fn http_date(ms: u64) -> String {
    let secs = (ms / 1000) as i64;
    let days = secs.div_euclid(86_400);
    let rem = secs.rem_euclid(86_400);
    let z = days + 719_468;
    let era = z.div_euclid(146_097);
    let doe = z - era * 146_097;
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = doy - (153 * mp + 2) / 5 + 1;
    let m = if mp < 10 { mp + 3 } else { mp - 9 };
    let y = yoe + era * 400 + i64::from(m <= 2);
    let wd = ["Thu", "Fri", "Sat", "Sun", "Mon", "Tue", "Wed"][days.rem_euclid(7) as usize];
    let mon = ["Jan", "Feb", "Mar", "Apr", "May", "Jun", "Jul", "Aug", "Sep", "Oct", "Nov", "Dec"][(m - 1) as usize];
    format!("{wd}, {d:02} {mon} {y} {:02}:{:02}:{:02} GMT", rem / 3600, rem % 3600 / 60, rem % 60)
}

/// One GET with a deadline on connecting, writing and reading, returning only the status. For health
/// checks of a possibly hung process (the gateway's `fetch` has no deadline and would hang with it).
pub fn probe(addr: &str, path: &str, timeout: std::time::Duration) -> Option<u16> {
    use std::net::ToSocketAddrs;
    let sa = addr.to_socket_addrs().ok()?.next()?;
    let mut s = std::net::TcpStream::connect_timeout(&sa, timeout).ok()?;
    s.set_read_timeout(Some(timeout)).ok()?;
    s.set_write_timeout(Some(timeout)).ok()?;
    let req = geo_gateway::http::Request { method: "GET".into(), path: path.into(), headers: vec![], body: vec![] };
    geo_gateway::http::write_request(&mut s, &req).ok()?;
    geo_gateway::http::read_response(&mut std::io::BufReader::new(s)).ok().map(|r| r.status)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn http_dates_round_trip() {
        assert_eq!(http_date_ms("Sun, 06 Nov 1994 08:49:37 GMT"), Some(784_111_777_000));
        assert_eq!(http_date(784_111_777_000), "Sun, 06 Nov 1994 08:49:37 GMT");
        let t = 1_800_000_000_000;
        assert_eq!(http_date_ms(&http_date(t)), Some(t));
        assert_eq!(http_date_ms("Sunday, 06-Nov-94 08:49:37 GMT"), None);
    }
}
