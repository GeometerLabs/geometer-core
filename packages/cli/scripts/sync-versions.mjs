#!/usr/bin/env node
/**
 * Synchronizes or verifies version parity across `@geometer/cli`, all 4
 * platform packages under `packages/cli/platforms/<platform>`, and any staged
 * binaries or third-party notices present inside `packages/cli/platforms/<platform>`.
 *
 * Usage:
 *   node scripts/sync-versions.mjs --check         # fail if any version or staged artifact mismatches
 *   node scripts/sync-versions.mjs 0.2.5           # bump wrapper + optionalDependencies + all platforms
 */

import { existsSync, readFileSync, writeFileSync } from "node:fs";
import { spawnSync } from "node:child_process";
import { dirname, resolve } from "node:path";
import { fileURLToPath } from "node:url";

const PLATFORMS = ["darwin-arm64", "darwin-x64", "linux-x64", "linux-arm64"];
const defaultPkgRoot = resolve(dirname(fileURLToPath(import.meta.url)), "..");

let pkgRoot = defaultPkgRoot;
let positionalArg;
for (let i = 2; i < process.argv.length; i += 1) {
  const token = process.argv[i];
  if (token === "--root" && process.argv[i + 1]) {
    pkgRoot = resolve(process.argv[++i]);
  } else if (!positionalArg) {
    positionalArg = token;
  }
}

const rootPkgPath = resolve(pkgRoot, "package.json");
const rootPkg = JSON.parse(readFileSync(rootPkgPath, "utf8"));

const arg = positionalArg;
const checkOnly = !arg || arg === "--check";
const targetVersion = checkOnly ? rootPkg.version : arg.replace(/^v/, "");
const hostPlatform = `${process.platform}-${process.arch}`;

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
  const platDir = resolve(pkgRoot, "platforms", plat);
  const platPath = resolve(platDir, "package.json");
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

    // Verify any staged THIRD_PARTY_NOTICES.txt and platform binaries match the declared version.
    const noticesPath = resolve(platDir, "THIRD_PARTY_NOTICES.txt");
    const hasNotices = existsSync(noticesPath);
    const geoBinPath = resolve(platDir, "bin", "geo");
    const verifyBinPath = resolve(platDir, "bin", "geo-verify");
    const hasGeoBin = existsSync(geoBinPath);
    const hasVerifyBin = existsSync(verifyBinPath);

    if (hasNotices) {
      const firstLine = readFileSync(noticesPath, "utf8").split(/\r?\n/, 1)[0]?.trim() || "";
      const match = /^Geometer\s+([^\s:]+):\s*third-party notices$/.exec(firstLine);
      if (!match) {
        errors.push(
          `platforms/${plat}/THIRD_PARTY_NOTICES.txt has unexpected header "${firstLine}", expected "Geometer ${expectedPlatVersion}: third-party notices"`,
        );
      } else if (match[1] !== expectedPlatVersion) {
        errors.push(
          `platforms/${plat}/THIRD_PARTY_NOTICES.txt is for version ${match[1]}, expected ${expectedPlatVersion} (remove stale staged notices or re-stage)`,
        );
      }
    }

    if ((hasGeoBin || hasVerifyBin) && !hasNotices) {
      errors.push(
        `platforms/${plat}/bin/ has staged binary without THIRD_PARTY_NOTICES.txt; re-stage binaries and notices for ${expectedPlatVersion}`,
      );
    }

    if (hasGeoBin && plat === hostPlatform) {
      const probe = spawnSync(geoBinPath, ["--version"], { encoding: "utf8" });
      if (probe.error || probe.status !== 0) {
        errors.push(
          `platforms/${plat}/bin/geo --version failed (${probe.error ? probe.error.message : `exit ${probe.status}`})`,
        );
      } else {
        const out = (probe.stdout || "").trim();
        const verMatch = /^geo\s+([^\s]+)/.exec(out);
        if (!verMatch) {
          errors.push(
            `platforms/${plat}/bin/geo --version produced unexpected output "${out}", expected "geo ${expectedPlatVersion}"`,
          );
        } else if (verMatch[1] !== expectedPlatVersion) {
          errors.push(
            `platforms/${plat}/bin/geo reports version ${verMatch[1]}, expected ${expectedPlatVersion} (remove stale staged binary or rebuild)`,
          );
        }
      }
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
