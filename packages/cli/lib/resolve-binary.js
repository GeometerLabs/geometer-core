/**
 * Shared native binary resolver and stdio-clean launcher for `@geometer/cli`.
 *
 * Resolves precompiled Rust binaries (`geo` and `geo-verify`) from the matching
 * optional platform package (`@geometer/cli-<os>-<cpu>`).
 *
 * Critical MCP stdio invariant:
 * - Never writes diagnostic output to `stdout` (all errors go strictly to
 *   `stderr`) so `npx -y @geometer/cli mcp serve` keeps `stdout` pure for
 *   MCP JSON-RPC framing in Claude Code, Cursor, and VS Code.
 *
 * Licensed under the Apache License, Version 2.0.
 */

"use strict";

const { spawn } = require("child_process");
const fs = require("fs");

/** Supported native platform packages mapped by `${process.platform}-${process.arch}`. */
const PLATFORM_PACKAGES = Object.freeze({
  "darwin-arm64": "@geometer/cli-darwin-arm64",
  "darwin-x64": "@geometer/cli-darwin-x64",
  "linux-x64": "@geometer/cli-linux-x64",
  "linux-arm64": "@geometer/cli-linux-arm64",
});

const SUPPORTED_PLATFORMS = Object.keys(PLATFORM_PACKAGES).join(", ");

/**
 * Resolves the absolute filesystem path to the requested native binary (`geo`
 * or `geo-verify`).
 *
 * Precedence:
 *   1. Explicit environment override (`GEO_BINARY_PATH` or `GEO_VERIFY_BINARY_PATH`)
 *   2. Matching optional npm platform package (`@geometer/cli-<os>-<cpu>/bin/<name>`)
 *
 * Returns `{ ok: true, path }` or `{ ok: false, message }` without exiting so
 * unit tests can exercise every resolution branch cleanly offline.
 */
function resolveBinary(options) {
  const binaryName = options.binaryName;
  const envVar = options.envVar;
  const env = options.env || process.env;
  const platform = options.platform || process.platform;
  const arch = options.arch || process.arch;
  const resolveFn = options.resolveFn || require.resolve;
  const existsFn = options.existsFn || fs.existsSync;

  const override = env[envVar];
  if (typeof override === "string" && override.trim() !== "") {
    const trimmed = override.trim();
    if (!existsFn(trimmed)) {
      return {
        ok: false,
        message: `${binaryName}: ${envVar} does not exist: ${trimmed}`,
      };
    }
    return { ok: true, path: trimmed };
  }

  const key = `${platform}-${arch}`;
  const pkg = PLATFORM_PACKAGES[key];
  if (!pkg) {
    const windowsHint =
      platform === "win32"
        ? [
            "On Windows, run inside WSL2 (Linux x64 is supported natively), or use our",
            "zero-install Hosted Charter MCP directly in Claude.ai / ChatGPT:",
            "  https://mcp.geometer.dev/mcp",
          ]
        : [
            "You can build from source with Rust (1.96+):",
            "  git clone https://github.com/GeometerLabs/geometer-core.git",
            "  cargo build --release -p geo-cli -p geo-verify",
          ];

    return {
      ok: false,
      message: [
        `${binaryName}: unsupported platform "${platform}" / architecture "${arch}".`,
        `Supported npm binary platforms: ${SUPPORTED_PLATFORMS}.`,
        "",
        ...windowsHint,
        "",
        `Or point ${envVar} at a prebuilt ${binaryName} binary.`,
      ].join("\n"),
    };
  }

  try {
    const resolved = resolveFn(`${pkg}/bin/${binaryName}`);
    if (!existsFn(resolved)) {
      return {
        ok: false,
        message: `${binaryName}: platform package "${pkg}" resolved to missing binary: ${resolved}`,
      };
    }
    return { ok: true, path: resolved };
  } catch {
    return {
      ok: false,
      message: [
        `${binaryName}: could not locate platform binary package "${pkg}".`,
        "",
        "Common causes:",
        "  - Installed with `--no-optional` or `--omit=optional`.",
        "  - `node_modules` was copied from a different OS or CPU architecture.",
        "",
        "To fix:",
        "  - Reinstall with optional dependencies enabled: npm install -g @geometer/cli",
        `  - Or install the platform package directly: npm install ${pkg}`,
        `  - Or set ${envVar} to a prebuilt ${binaryName} binary.`,
      ].join("\n"),
    };
  }
}

/**
 * Spawns the resolved native binary with inherited stdio and forwards POSIX
 * termination signals cleanly (important for long-running `geo mcp serve`).
 */
function runBinary(options) {
  const result = resolveBinary(options);
  if (!result.ok) {
    console.error(result.message);
    process.exit(2);
  }

  const args = Array.isArray(options.args) ? options.args : process.argv.slice(2);
  const child = spawn(result.path, args, {
    stdio: "inherit",
    windowsHide: true,
  });

  // Forward termination signals to the child so MCP hosts never leave orphans.
  const signals = ["SIGINT", "SIGTERM", "SIGHUP"];
  const handlers = new Map();
  for (const sig of signals) {
    const fn = () => {
      if (!child.killed) {
        try {
          child.kill(sig);
        } catch {
          /* child already exited */
        }
      }
    };
    handlers.set(sig, fn);
    process.on(sig, fn);
  }

  const cleanup = () => {
    for (const [sig, fn] of handlers) {
      process.off(sig, fn);
    }
  };

  child.on("error", (err) => {
    cleanup();
    console.error(
      `${options.binaryName}: failed to execute "${result.path}": ${err.message}`,
    );
    process.exit(2);
  });

  child.on("exit", (code, signal) => {
    cleanup();
    if (signal) {
      try {
        process.kill(process.pid, signal);
      } catch {
        process.exit(1);
      }
      return;
    }
    process.exit(typeof code === "number" ? code : 2);
  });
}

module.exports = {
  PLATFORM_PACKAGES,
  SUPPORTED_PLATFORMS,
  resolveBinary,
  runBinary,
};
