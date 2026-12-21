//! Text that looks like a secret (ADR-0046). Two uses:
//!
//! - **Before signing**: every free-text field of a manifest is scrubbed, so
//!   a key that reached a rule check's detail (a tool argument, an error
//!   message) never enters signed, content-addressed bytes, which can only be
//!   "removed" later by issuing a derivative. What was removed is described,
//!   never quoted.
//! - **Before export**: a payload that looks like it holds a secret is
//!   withheld (`withheld_secret`) instead of copied.
//!
//! Detection is pattern based and deliberately over-eager: a false positive
//! withholds a file or replaces a word; a false negative leaks. It is not a
//! guarantee that nothing secret remains, and the export says so.

/// Known token prefixes and the shortest tail that makes them a token.
const PREFIXES: &[(&str, usize, &str)] = &[
    ("sk-ant-", 16, "an API key"),
    ("sk-proj-", 16, "an API key"),
    ("sk_live_", 12, "a payment key"),
    ("sk_test_", 12, "a payment key"),
    ("rk_live_", 12, "a payment key"),
    ("sk-", 20, "an API key"),
    ("ghp_", 20, "a GitHub token"),
    ("gho_", 20, "a GitHub token"),
    ("ghs_", 20, "a GitHub token"),
    ("github_pat_", 20, "a GitHub token"),
    ("glpat-", 16, "a GitLab token"),
    ("xoxb-", 16, "a Slack token"),
    ("xoxp-", 16, "a Slack token"),
    ("AKIA", 16, "a cloud access key"),
    ("ASIA", 16, "a cloud access key"),
    ("AIza", 30, "a cloud API key"),
    ("hf_", 20, "an API token"),
    ("gm-", 20, "an API key"),
];

/// Names whose value is a secret when assigned (`name=value`, `"name": "value"`).
const NAMES: &[&str] = &[
    "password",
    "passwd",
    "secret",
    "token",
    "api_key",
    "apikey",
    "api-key",
    "private_key",
    "access_key",
    "client_secret",
    "authorization",
    "credential",
];

fn token_char(c: u8) -> bool {
    c.is_ascii_alphanumeric() || c == b'_' || c == b'-'
}

/// Spans `[start, end)` of `s` that look like secrets, with what they look like.
pub fn find(s: &str, extra: &[String]) -> Vec<(usize, usize, &'static str)> {
    let b = s.as_bytes();
    let mut out: Vec<(usize, usize, &'static str)> = vec![];
    // Exact values known to be secrets (the person's own keys from the environment).
    for v in extra.iter().filter(|v| v.len() >= 8) {
        let mut from = 0;
        while let Some(i) = s[from..].find(v.as_str()) {
            out.push((from + i, from + i + v.len(), "a key from this computer's settings"));
            from += i + v.len();
        }
    }
    // Private key blocks.
    let mut from = 0;
    while let Some(i) = s[from..].find("-----BEGIN") {
        let start = from + i;
        let rest = &s[start..];
        if rest.as_bytes()[..rest.len().min(80)].windows(11).any(|w| w == b"PRIVATE KEY") {
            let end = rest
                .find("-----END")
                .map(|j| start + j + rest[j..].find('\n').unwrap_or(rest.len() - j))
                .unwrap_or(s.len());
            out.push((start, end.max(start + 10), "a private key"));
            from = end.max(start + 10).min(s.len());
        } else {
            from = start + 10;
        }
        if from >= s.len() {
            break;
        }
    }
    // Known token prefixes, at a word boundary.
    for (p, min, what) in PREFIXES {
        let mut from = 0;
        while let Some(i) = s[from..].find(p) {
            let start = from + i;
            let boundary = start == 0 || !token_char(b[start - 1]);
            let mut end = start + p.len();
            while end < b.len() && token_char(b[end]) {
                end += 1;
            }
            if boundary && end - start - p.len() >= *min {
                out.push((start, end, what));
            }
            from = start + p.len();
        }
    }
    // Bearer tokens.
    let lower = s.to_ascii_lowercase();
    let mut from = 0;
    while let Some(i) = lower[from..].find("bearer ") {
        let start = from + i + 7;
        let mut end = start;
        while end < b.len()
            && (token_char(b[end]) || b[end] == b'.' || b[end] == b'=' || b[end] == b'/' || b[end] == b'+')
        {
            end += 1;
        }
        if end - start >= 16 {
            out.push((start, end, "a bearer token"));
        }
        from = start;
    }
    // name = value / "name": "value".
    for n in NAMES {
        let mut from = 0;
        while let Some(i) = lower[from..].find(n) {
            let mut j = from + i + n.len();
            // allow a suffix like _value, quotes, spaces, then = or :
            while j < b.len() && (b[j].is_ascii_alphanumeric() || b[j] == b'_') && j - (from + i) < n.len() + 12 {
                j += 1;
            }
            let mut k = j;
            while k < b.len() && (b[k] == b'"' || b[k] == b'\'' || b[k] == b' ') {
                k += 1;
            }
            if k < b.len() && (b[k] == b'=' || b[k] == b':') {
                k += 1;
                while k < b.len() && (b[k] == b' ' || b[k] == b'"' || b[k] == b'\'') {
                    k += 1;
                }
                let start = k;
                let mut end = k;
                while end < b.len() && !b" \t\r\n\"',;}&".contains(&b[end]) {
                    end += 1;
                }
                // A value of at least 8 characters that is not obviously a placeholder or a reference.
                let v = &s[start..end];
                let placeholder = v.starts_with('$')
                    || v.starts_with('<')
                    || v.starts_with("slot:")
                    || v.eq_ignore_ascii_case("null")
                    || v.eq_ignore_ascii_case("none")
                    || v.eq_ignore_ascii_case("redacted")
                    || v.chars().all(|c| c == '*' || c == 'x' || c == 'X');
                if end - start >= 8 && !placeholder {
                    out.push((start, end, "a password or token"));
                }
            }
            from = from + i + n.len();
        }
    }
    out.sort();
    // Merge overlaps.
    let mut merged: Vec<(usize, usize, &'static str)> = vec![];
    for (a, z, w) in out {
        match merged.last_mut() {
            Some(m) if a <= m.1 => m.1 = m.1.max(z),
            _ => merged.push((a, z, w)),
        }
    }
    merged
}

/// Values of this process's environment variables whose names say they are
/// secrets (keys the person configured, for example `GEO_MODEL_API_KEY`).
pub fn known_values() -> Vec<String> {
    std::env::vars()
        .filter(|(k, v)| {
            let k = k.to_ascii_uppercase();
            v.len() >= 8 && ["KEY", "TOKEN", "SECRET", "PASSWORD", "PASSWD"].iter().any(|n| k.contains(n))
        })
        .map(|(_, v)| v)
        .collect()
}

/// Replace every secret-looking span with a marker; returns the new text and
/// a description of each replacement (never the value).
pub fn scrub(s: &str, extra: &[String]) -> (String, Vec<&'static str>) {
    let spans = find(s, extra);
    if spans.is_empty() {
        return (s.to_string(), vec![]);
    }
    let mut out = String::new();
    let mut at = 0;
    let mut what = vec![];
    for (a, z, w) in spans {
        if a < at || !s.is_char_boundary(a) || !s.is_char_boundary(z) {
            continue;
        }
        out.push_str(&s[at..a]);
        out.push_str("[removed: it looked like a secret]");
        what.push(w);
        at = z;
    }
    out.push_str(&s[at..]);
    (out, what)
}

/// Does this payload look like it holds a secret? Returns what it looks like.
pub fn detect(bytes: &[u8], extra: &[String]) -> Option<&'static str> {
    let s = String::from_utf8_lossy(bytes);
    find(&s, extra).first().map(|x| x.2)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn finds_tokens_assignments_and_keys_but_not_digests() {
        let digest = format!("sha256:{}", "a".repeat(64));
        assert!(find(&digest, &[]).is_empty());
        assert!(find(&format!("key:{}", "b".repeat(64)), &[]).is_empty());
        assert!(find("refund rr-1 for order o-1 twice", &[]).is_empty());
        let (t, w) = scrub("call failed: Authorization: Bearer abcdefghijklmnopqrstuvwxyz0123", &[]);
        assert!(!t.contains("abcdefghijklmnop"), "{t}");
        assert!(!w.is_empty());
        let (t, _) = scrub("api_key=sk-live-1234567890abcdefghij&x=1", &[]);
        assert!(!t.contains("1234567890abcdef"), "{t}");
        let (t, _) = scrub(r#"{"password": "hunter2hunter2", "user": "a"}"#, &[]);
        assert!(!t.contains("hunter2"), "{t}");
        assert!(t.contains("\"user\""));
        let (t, _) = scrub("token: $GITHUB_TOKEN", &[]);
        assert!(t.contains("$GITHUB_TOKEN"), "a reference is not a secret: {t}");
        let pem = "-----BEGIN PRIVATE KEY-----\nMIIEvQIBADANBg\n-----END PRIVATE KEY-----\nafter";
        let (t, _) = scrub(pem, &[]);
        assert!(!t.contains("MIIEvQ") && t.contains("after"), "{t}");
        let (t, _) = scrub("the key is AKIAABCDEFGHIJKLMNOP here", &[]);
        assert!(!t.contains("AKIAABCDEFGHIJKLMNOP"));
        let (t, _) = scrub("value plantedvalue123 here", &["plantedvalue123".into()]);
        assert!(!t.contains("plantedvalue123"));
        assert!(detect(b"nothing here", &[]).is_none());
        assert!(detect(b"export GH=ghp_abcdefghijklmnopqrstuvwxyz", &[]).is_some());
    }
}
