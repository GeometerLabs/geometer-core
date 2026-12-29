#!/usr/bin/env node
/**
 * Stages compiled Rust binaries (`geo` and `geo-verify`) and their licence files
 * into `packages/cli/platforms/<platform>/` prior to `npm publish`.
 *
 * Usage:
 *   node scripts/stage-binary.mjs --platform darwin-arm64 --bin-dir ../../target/release --notices DIR
 *
 * DIR is what `tools/release/notices.sh DIR <version>` made. The programs contain
 * open-source parts whose licences ask for their text to come along, and npm
 * leaves out a missing file without a word, so staging stops without them.
 */

import { chmodSync, copyFileSync, existsSync, mkdirSync, readFileSync, statSync } from "node:fs";
import { spawnSync } from "node:child_process";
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
    } else if (argv[i] === "--notices" && argv[i + 1]) {
      args.notices = argv[++i];
    }
  }
  return args;
}

const { platform = `${process.platform}-${process.arch}`, binDir, notices } = parseArgs(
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
const targetPkg = JSON.parse(readFileSync(resolve(targetPlatformDir, "package.json"), "utf8"));
const expectedVersion = targetPkg.version;
const hostPlatform = `${process.platform}-${process.arch}`;

// Validate notices and host binary version BEFORE copying so stale binaries/notices never get staged.
for (const name of ["LICENSE", "NOTICE", "THIRD_PARTY_NOTICES.txt"]) {
  const src = resolve(notices || "", name);
  if (!notices || !existsSync(src)) {
    console.error(`Missing ${name}. Make the licence files with: tools/release/notices.sh DIR <version>, then name DIR with --notices`);
    process.exit(1);
  }
}
const noticesFirstLine = readFileSync(resolve(notices, "THIRD_PARTY_NOTICES.txt"), "utf8")
  .split(/\r?\n/, 1)[0]
  ?.trim() || "";
const noticesVerMatch = /^Geometer\s+([^\s:]+):\s*third-party notices$/.exec(noticesFirstLine);
if (!noticesVerMatch || noticesVerMatch[1] !== expectedVersion) {
  console.error(
    `Refusing to stage mismatched THIRD_PARTY_NOTICES.txt: header is "${noticesFirstLine}", expected "Geometer ${expectedVersion}: third-party notices".`,
  );
  process.exit(1);
}

for (const name of ["geo", "geo-verify"]) {
  const src = resolve(sourceDir, name);
  if (!existsSync(src)) {
    console.error(`Missing compiled binary: ${src}`);
    console.error("Build it first with: cargo build --release -p geo-cli -p geo-verify");
    process.exit(1);
  }
}

if (platform === hostPlatform) {
  const srcGeo = resolve(sourceDir, "geo");
  const probe = spawnSync(srcGeo, ["--version"], { encoding: "utf8" });
  const out = (probe.stdout || "").trim();
  const verMatch = /^geo\s+([^\s]+)/.exec(out);
  if (probe.error || probe.status !== 0 || !verMatch || verMatch[1] !== expectedVersion) {
    console.error(
      `Refusing to stage mismatched ${srcGeo}: \`geo --version\` returned "${out}" (exit ${probe.status}), expected "geo ${expectedVersion}".`,
    );
    process.exit(1);
  }
}

const targetBinDir = resolve(targetPlatformDir, "bin");
mkdirSync(targetBinDir, { recursive: true });

for (const name of ["geo", "geo-verify"]) {
  const src = resolve(sourceDir, name);
  const dest = resolve(targetBinDir, name);
  copyFileSync(src, dest);
  chmodSync(dest, 0o755);
  const sizeMb = (statSync(dest).size / (1024 * 1024)).toFixed(2);
  console.log(`Staged ${name} -> platforms/${platform}/bin/${name} (${sizeMb} MB)`);
}

for (const name of ["LICENSE", "NOTICE", "THIRD_PARTY_NOTICES.txt"]) {
  const src = resolve(notices, name);
  copyFileSync(src, resolve(targetPlatformDir, name));
}
// The wrapper package holds only our own code.
copyFileSync(resolve(repoRoot, "LICENSE"), resolve(pkgRoot, "LICENSE"));
