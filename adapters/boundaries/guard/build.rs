//! Builds the licence lease's public keys into geo-guard (plan B13, ADR-0062 and ADR-0070).
//!
//! `GEO_GUARD_LICENCE_KEYS`, an absolute path, names the file of public keys; the release build of the Guard image sets
//! it to the file of fleet's production public keys. Without it the committed placeholder `licence-keys.txt` is read,
//! which holds no key: a Guard built from it checks no lease, so it restricts no shop (a development build, and the
//! `geo` downloads' geo-guard). The tests that run a Guard on a lease set it to `tests/fixtures/licence-test-key.txt`
//! (RFC 8032's published test key). The keys decide the kind of build (`licence_keys::Build`): a build with production
//! keys refuses to run a shop's Guard without the `[licence]` block, and no setting turns that off. The test key beside
//! other keys fails the build. Only public keys are read here; a private key is never part of any build.

// The build script uses only the parser and the mix check; the rest is for the crate.
#[allow(dead_code)]
#[path = "src/licence_keys.rs"]
mod licence_keys;

use std::path::PathBuf;

fn main() {
    let manifest = PathBuf::from(std::env::var("CARGO_MANIFEST_DIR").expect("CARGO_MANIFEST_DIR"));
    println!("cargo:rerun-if-changed=build.rs");
    println!("cargo:rerun-if-changed=src/licence_keys.rs");
    println!("cargo:rerun-if-env-changed=GEO_GUARD_LICENCE_KEYS");
    let over = std::env::var("GEO_GUARD_LICENCE_KEYS").ok().filter(|v| !v.trim().is_empty());
    let (file, from) = match &over {
        Some(p) => {
            let p = PathBuf::from(p.trim());
            if !p.is_absolute() {
                panic!(
                    "GEO_GUARD_LICENCE_KEYS must be an absolute path (a build script runs in {}), not {}",
                    manifest.display(),
                    p.display()
                );
            }
            (p, "GEO_GUARD_LICENCE_KEYS")
        }
        None => (manifest.join("licence-keys.txt"), "placeholder"),
    };
    println!("cargo:rerun-if-changed={}", file.display());
    let text = std::fs::read_to_string(&file)
        .unwrap_or_else(|e| panic!("the licence keys file {} cannot be read: {e}", file.display()));
    let keys = licence_keys::parse(&text).unwrap_or_else(|e| panic!("{}: {e}", file.display()));
    if over.is_some() && keys.is_empty() {
        panic!("{} (GEO_GUARD_LICENCE_KEYS) holds no key: name a file with at least one public key", file.display());
    }
    // A release must never accept a lease anyone can sign (ADR-0070).
    if let Err(e) = licence_keys::check_mix(&keys) {
        panic!("{}: {e}", file.display());
    }
    let mut src = String::from(
        "// Written by build.rs from the licence keys file (ADR-0062). Public keys only.\npub static BUILT_IN_KEYS: &[[u8; 32]] = &[\n",
    );
    for k in &keys {
        src.push_str(&format!("    {k:?},\n"));
    }
    src.push_str("];\n");
    src.push_str(&format!("pub static KEYS_FROM: &str = {from:?};\n"));
    let out = PathBuf::from(std::env::var("OUT_DIR").expect("OUT_DIR")).join("licence_keys.rs");
    std::fs::write(&out, src).unwrap_or_else(|e| panic!("{}: {e}", out.display()));
}
