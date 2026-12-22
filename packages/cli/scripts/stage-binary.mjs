#!/usr/bin/env node
/**
 * Stages compiled Rust binaries (`geo` and `geo-verify`) and the Apache-2.0
 * `LICENSE` file into `packages/cli/platforms/<platform>/bin/` prior to `npm publish`.
 *
 * Usage:
 *   node scripts/stage-binary.mjs --platform darwin-arm64 --bin-dir ../../target/release
 */

import { chmodSync, copyFileSync, existsSync, mkdirSync, statSync } from "node:fs";
import { dirname, resolve } from "node:path";
import { fileURLToPath } from "node:url";

const VALID_PLATFORMS = new Set([
  "darwin-arm64",
  "darwin-x64",
  "linux-x64",
  "linux-arm64",
]);

const here = dirname(fileURLToPath(import.meta.url));
const pkgRoot = resolve(here, "..");
const repoRoot = resolve(pkgRoot, "../..");

function parseArgs(argv) {
  const args = {};
  for (let i = 0; i < argv.length; i += 1) {
    if (argv[i] === "--platform" && argv[i + 1]) {
      args.platform = argv[++i];
    } else if (argv[i] === "--bin-dir" && argv[i + 1]) {
      args.binDir = argv[++i];
    }
  }
  return args;
}

const { platform = `${process.platform}-${process.arch}`, binDir } = parseArgs(
  process.argv.slice(2),
);

if (!VALID_PLATFORMS.has(platform)) {
  console.error(
    `Unsupported platform "${platform}". Choose one of: ${[...VALID_PLATFORMS].join(", ")}`,
  );
  process.exit(1);
}

const sourceDir = resolve(
  pkgRoot,
  binDir || "../../target/release",
);
const targetPlatformDir = resolve(pkgRoot, "platforms", platform);
const targetBinDir = resolve(targetPlatformDir, "bin");
mkdirSync(targetBinDir, { recursive: true });

for (const name of ["geo", "geo-verify"]) {
  const src = resolve(sourceDir, name);
  if (!existsSync(src)) {
    console.error(`Missing compiled binary: ${src}`);
    console.error("Build it first with: cargo build --release -p geo-cli -p geo-verify");
    process.exit(1);
  }
  const dest = resolve(targetBinDir, name);
  copyFileSync(src, dest);
  chmodSync(dest, 0o755);
  const sizeMb = (statSync(dest).size / (1024 * 1024)).toFixed(2);
  console.log(`Staged ${name} -> platforms/${platform}/bin/${name} (${sizeMb} MB)`);
}

// Copy repo-root Apache-2.0 LICENSE into both wrapper and platform package for clean npm tarballs.
const licenseSrc = existsSync(resolve(repoRoot, "LICENSE"))
  ? resolve(repoRoot, "LICENSE")
  : resolve(repoRoot, "LICENSE-APACHE");
if (existsSync(licenseSrc)) {
  copyFileSync(licenseSrc, resolve(pkgRoot, "LICENSE"));
  copyFileSync(licenseSrc, resolve(targetPlatformDir, "LICENSE"));
}
