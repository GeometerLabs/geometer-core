//! The file of licence public keys built into Guard (plan B13, ADR-0062), and what kind of build those keys make
//! (ADR-0070). `build.rs` reads it at compile time with this same code (`#[path]`), and the tests call it, so the file
//! is read one way.
//!
//! One key per line: 64 hexadecimal characters (the public half fleet's `licence key show` prints), optionally followed
//! by spaces and a `#` note. Blank lines and lines that start with `#` are notes. Anything else is refused, so a PEM file
//! or a stray line fails the build instead of being skipped.

/// RFC 8032's published TEST 1 public key (section 7.1): fleet's test vectors are signed with it, and anyone can sign
/// with it. A build that holds it is a test build, never a release (ADR-0070).
pub const TEST_PUBLIC_KEY: [u8; 32] = [
    0xd7, 0x5a, 0x98, 0x01, 0x82, 0xb1, 0x0a, 0xb7, 0xd5, 0x4b, 0xfe, 0xd3, 0xc9, 0x64, 0x07, 0x3a, 0x0e, 0xe1, 0x72,
    0xf3, 0xda, 0xa6, 0x23, 0x25, 0xaf, 0x02, 0x1a, 0x68, 0xf7, 0x07, 0x51, 0x1a,
];

/// The keys in `text`, in order. A malformed line or the same key twice is refused, naming the line.
pub fn parse(text: &str) -> Result<Vec<[u8; 32]>, String> {
    let mut out: Vec<[u8; 32]> = vec![];
    for (i, raw) in text.lines().enumerate() {
        let line = raw.split('#').next().unwrap_or("").trim();
        if line.is_empty() {
            continue;
        }
        if line.len() != 64 || !line.bytes().all(|b| b.is_ascii_hexdigit()) {
            return Err(format!(
                "line {}: a licence public key is 64 hexadecimal characters (what fleet's `licence key show` prints); this line is not one",
                i + 1
            ));
        }
        let mut key = [0u8; 32];
        for (j, byte) in key.iter_mut().enumerate() {
            *byte = u8::from_str_radix(&line[2 * j..2 * j + 2], 16).map_err(|e| format!("line {}: {e}", i + 1))?;
        }
        if out.contains(&key) {
            return Err(format!("line {}: the same key is listed twice", i + 1));
        }
        out.push(key);
    }
    Ok(out)
}

/// What a set of built-in keys makes of a Guard (ADR-0070). Decided by the keys alone, so nothing in a configuration
/// file can change it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Build {
    /// No key (the committed placeholder): a development build. It can take no lease, so it restricts no shop, and a
    /// Guard needs no `[licence]` block. As before ADR-0070.
    Placeholder,
    /// RFC 8032's published test key only: the tests, the test image and the Docker proof. A shop Guard with a
    /// `[licence]` block is held to the lease as a release is, but a Guard without the block still starts, so the
    /// whole test suite (whose Guards have none) runs on it.
    Test,
    /// Fleet's production key or keys (none of them the test key): a release. Besides what a test build does, a Guard
    /// that serves a shop refuses to start without the `[licence]` block.
    Production,
}

impl Build {
    pub fn as_str(self) -> &'static str {
        match self {
            Build::Placeholder => "placeholder",
            Build::Test => "test",
            Build::Production => "production",
        }
    }
}

/// The kind of build these keys make. The test key beside other keys is refused (`check_mix`), so it never reaches here
/// from `build.rs`; if it did, it would count as a test build.
pub fn build_of(keys: &[[u8; 32]]) -> Build {
    if keys.is_empty() {
        Build::Placeholder
    } else if keys.contains(&TEST_PUBLIC_KEY) {
        Build::Test
    } else {
        Build::Production
    }
}

/// Refuses the published test key beside any other key: a release must not accept a lease anyone can sign, and a test
/// build has no use for a production key. `build.rs` fails the build with this.
pub fn check_mix(keys: &[[u8; 32]]) -> Result<(), String> {
    if keys.len() > 1 && keys.contains(&TEST_PUBLIC_KEY) {
        return Err("RFC 8032's published test key is listed beside other keys: anyone can sign a lease with it, so a build holds either the test key alone (a test build) or fleet's production keys without it (a release)".into());
    }
    Ok(())
}
