//! The embedded gateway binary (see build.rs).

/// Static Linux geo-gateway for `TARGET`.
pub const BINARY: &[u8] = include_bytes!(concat!(env!("OUT_DIR"), "/geo-gateway"));
pub const TARGET: &str = env!("GEO_GATEWAY_TARGET");
