#!/usr/bin/env node
/**
 * Synchronizes or verifies version parity across `@geometer/cli` and all 4
 * platform packages under `packages/cli/platforms/*`.
 *
 * Usage:
 *   node scripts/sync-versions.mjs --check         # fail if any version mismatches
 *   node scripts/sync-versions.mjs 0.2.1           # bump wrapper + optionalDependencies + all platforms
 */

import { readFileSync, writeFileSync } from "node:fs";
import { dirname, resolve } from "node:path";
import { fileURLToPath } from "node:url";

const PLATFORMS = ["darwin-arm64", "darwin-x64", "linux-x64", "linux-arm64"];
const pkgRoot = resolve(dirname(fileURLToPath(import.meta.url)), "..");
const rootPkgPath = resolve(pkgRoot, "package.json");
const rootPkg = JSON.parse(readFileSync(rootPkgPath, "utf8"));

const arg = process.argv[2];
const checkOnly = !arg || arg === "--check";
const targetVersion = checkOnly ? rootPkg.version : arg.replace(/^v/, "");

if (!/^\d+\.\d+\.\d+(?:-[0-9A-Za-z.-]+)?$/.test(targetVersion)) {
  console.error(`Invalid semver version: "${targetVersion}"`);
  process.exit(1);
}

const errors = [];
const expectedPlatVersion = checkOnly
  ? rootPkg.optionalDependencies?.[`@geometer/cli-${PLATFORMS[0]}`] || targetVersion
  : targetVersion;

if (!checkOnly) {
  rootPkg.version = targetVersion;
} else {
  const rootMajorMinor = targetVersion.split(".").slice(0, 2).join(".");
  const platMajorMinor = String(expectedPlatVersion).split(".").slice(0, 2).join(".");
  if (rootMajorMinor !== platMajorMinor) {
    errors.push(
      `root version ${targetVersion} and platform binary version ${expectedPlatVersion} must share major.minor`,
    );
  }
}

for (const plat of PLATFORMS) {
  const pkgName = `@geometer/cli-${plat}`;
  const platPath = resolve(pkgRoot, "platforms", plat, "package.json");
  const platPkg = JSON.parse(readFileSync(platPath, "utf8"));

  if (checkOnly) {
    if (rootPkg.optionalDependencies?.[pkgName] !== expectedPlatVersion) {
      errors.push(
        `package.json optionalDependencies["${pkgName}"] is ${rootPkg.optionalDependencies?.[pkgName]}, expected ${expectedPlatVersion}`,
      );
    }
    if (platPkg.version !== expectedPlatVersion) {
      errors.push(`platforms/${plat}/package.json version is ${platPkg.version}, expected ${expectedPlatVersion}`);
    }
  } else {
    rootPkg.optionalDependencies[pkgName] = targetVersion;
    platPkg.version = targetVersion;
    writeFileSync(platPath, `${JSON.stringify(platPkg, null, 2)}\n`);
  }
}

if (checkOnly) {
  if (errors.length > 0) {
    console.error("Version parity check failed:\n" + errors.map((e) => `  - ${e}`).join("\n"));
    process.exit(1);
  }
  console.log(
    `OK: @geometer/cli@${targetVersion} aligned with all ${PLATFORMS.length} platform packages (${expectedPlatVersion}).`,
  );
} else {
  writeFileSync(rootPkgPath, `${JSON.stringify(rootPkg, null, 2)}\n`);
  console.log(`Updated @geometer/cli and all ${PLATFORMS.length} platform packages to ${targetVersion}.`);
}
