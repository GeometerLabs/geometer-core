//! Cross-compile geo-gateway as a static musl binary for the Linux
//! architecture matching this build's target, so an installed `geo` carries
//! the gateway it places into sandboxes (no source checkout, no image pull).

use std::path::PathBuf;
use std::process::Command;

fn main() {
    let arch = std::env::var("CARGO_CFG_TARGET_ARCH").unwrap();
    let target = match arch.as_str() {
        "aarch64" => "aarch64-unknown-linux-musl",
        "x86_64" => "x86_64-unknown-linux-musl",
        other => panic!("no gateway target for architecture {other}"),
    };
    let manifest = PathBuf::from(std::env::var("CARGO_MANIFEST_DIR").unwrap());
    let workspace = manifest.join("../..").canonicalize().unwrap();
    let out = PathBuf::from(std::env::var("OUT_DIR").unwrap());
    let tdir = out.join("gw-target");
    let cargo = std::env::var("CARGO").unwrap_or_else(|_| "cargo".into());
    // The gateway terminates TLS with rustls + ring (R11, ADR-0022), and ring compiles C for the
    // musl target. Use the caller's cross compiler (CC_<triple>) if there is one, else `zig cc`.
    let triple = target.replace('-', "_");
    let (cc_var, ar_var) = (format!("CC_{triple}"), format!("AR_{triple}"));
    let wrapper = workspace.join("tools/zig-cc-musl.sh");
    let mut cmd = Command::new(cargo);
    if std::env::var_os(&cc_var).is_none() && std::env::var_os("TARGET_CC").is_none() && zig_on_path() {
        cmd.env(&cc_var, &wrapper);
        if std::env::var_os(&ar_var).is_none() {
            cmd.env(&ar_var, "ar");
        }
    }
    // The gateway is part of every `geo`, so it names no folder of the computer that built it: its panic messages say /src and /cargo. The
    // flags of the caller do not come through, because they are for the caller's target. (0x1f separates flags, so a folder can hold a space.)
    let cargo_home =
        std::env::var("CARGO_HOME").unwrap_or_else(|_| std::env::var("HOME").unwrap_or_default() + "/.cargo");
    let flags = [
        format!("--remap-path-prefix={}=/src", workspace.display()),
        format!("--remap-path-prefix={cargo_home}=/cargo"),
    ];
    println!("cargo:rerun-if-env-changed={cc_var}");
    println!("cargo:rerun-if-env-changed={ar_var}");
    println!("cargo:rerun-if-env-changed=TARGET_CC");
    println!("cargo:rerun-if-changed={}", wrapper.display());
    let status = cmd
        .current_dir(&workspace)
        .env_remove("CARGO_TARGET_DIR")
        .env_remove("RUSTFLAGS")
        .env("CARGO_ENCODED_RUSTFLAGS", flags.join("\u{1f}"))
        .args(["build", "-q", "--release", "--offline", "-p", "geo-gateway", "--target", target, "--target-dir"])
        .arg(&tdir)
        .args(["--config", "profile.release.strip=true", "--config", "profile.release.debug=false"])
        .status()
        .expect("running cargo for geo-gateway");
    assert!(
        status.success(),
        "building geo-gateway for {target} failed. The gateway links rustls with ring, which compiles C for the \
         musl target: install zig (`zig cc` is used automatically, tools/zig-cc-musl.sh) or set {cc_var} to a \
         {target} cross compiler"
    );
    std::fs::copy(tdir.join(target).join("release/geo-gateway"), out.join("geo-gateway")).unwrap();
    println!("cargo:rustc-env=GEO_GATEWAY_TARGET={target}");
    for p in [
        "adapters/boundaries/gateway/src",
        "adapters/boundaries/gateway/Cargo.toml",
        "crates/geo-contracts/src",
        "crates/geo-rules/src",
        "Cargo.lock",
    ] {
        println!("cargo:rerun-if-changed={}", workspace.join(p).display());
    }
}

fn zig_on_path() -> bool {
    Command::new("zig")
        .arg("version")
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null())
        .status()
        .is_ok_and(|s| s.success())
}
