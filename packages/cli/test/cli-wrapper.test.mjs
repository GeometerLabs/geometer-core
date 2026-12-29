import test from "node:test";
import assert from "node:assert/strict";
import { chmodSync, mkdtempSync, mkdirSync, readFileSync, rmSync, writeFileSync } from "node:fs";
import { spawnSync } from "node:child_process";
import { tmpdir } from "node:os";
import { dirname, resolve } from "node:path";
import { fileURLToPath } from "node:url";
import { createRequire } from "node:module";

const require = createRequire(import.meta.url);
const pkgRoot = resolve(dirname(fileURLToPath(import.meta.url)), "..");
const { PLATFORM_PACKAGES, resolveBinary } = require(resolve(pkgRoot, "lib/resolve-binary.js"));

test("root package.json keeps a single npx-safe bin entry and valid platform parity", () => {
  const rootPkg = JSON.parse(readFileSync(resolve(pkgRoot, "package.json"), "utf8"));
  assert.equal(rootPkg.name, "@geometer/cli");
  assert.equal(rootPkg.license, "Apache-2.0");
  // Single bin entry guarantees `npx -y @geometer/cli ...` never hits npm's multi-bin ambiguity.
  assert.deepEqual(rootPkg.bin, {
    geo: "bin/geo.js",
  });

  const expectedPlatVersion = rootPkg.optionalDependencies["@geometer/cli-darwin-arm64"];
  assert.equal(
    rootPkg.version.split(".").slice(0, 2).join("."),
    expectedPlatVersion.split(".").slice(0, 2).join("."),
  );

  for (const [key, pkgName] of Object.entries(PLATFORM_PACKAGES)) {
    const [os, cpu] = key.split("-");
    assert.equal(rootPkg.optionalDependencies[pkgName], expectedPlatVersion, pkgName);
    const platPkg = JSON.parse(
      readFileSync(resolve(pkgRoot, "platforms", key, "package.json"), "utf8"),
    );
    assert.equal(platPkg.name, pkgName);
    assert.equal(platPkg.version, expectedPlatVersion);
    assert.equal(platPkg.license, "Apache-2.0");
    assert.deepEqual(platPkg.os, [os]);
    assert.deepEqual(platPkg.cpu, [cpu]);
    assert.ok(platPkg.files.includes("bin/geo"));
    assert.ok(platPkg.files.includes("bin/geo-verify"));
    // The programs contain open-source parts, whose licences have to come along.
    for (const name of ["LICENSE", "NOTICE", "THIRD_PARTY_NOTICES.txt"]) assert.ok(platPkg.files.includes(name), name);
  }
});

test("resolveBinary honors explicit env override and fails closed when override path is missing", () => {
  const ok = resolveBinary({
    binaryName: "geo",
    envVar: "GEO_BINARY_PATH",
    env: { GEO_BINARY_PATH: "/opt/custom/geo" },
    existsFn: (p) => p === "/opt/custom/geo",
  });
  assert.deepEqual(ok, { ok: true, path: "/opt/custom/geo" });

  const missing = resolveBinary({
    binaryName: "geo",
    envVar: "GEO_BINARY_PATH",
    env: { GEO_BINARY_PATH: "/nope/geo" },
    existsFn: () => false,
  });
  assert.equal(missing.ok, false);
  assert.match(missing.message, /GEO_BINARY_PATH does not exist/);
});

test("resolveBinary maps supported platforms to the exact optional platform package", () => {
  for (const [key, pkgName] of Object.entries(PLATFORM_PACKAGES)) {
    const [platform, arch] = key.split("-");
    const res = resolveBinary({
      binaryName: "geo",
      envVar: "GEO_BINARY_PATH",
      env: {},
      platform,
      arch,
      resolveFn: (spec) => `/mock/node_modules/${spec}`,
      existsFn: () => true,
    });
    assert.deepEqual(res, {
      ok: true,
      path: `/mock/node_modules/${pkgName}/bin/geo`,
    });
  }
});

test("resolveBinary gives Windows users a WSL2 + Hosted MCP hint and never throws", () => {
  const win = resolveBinary({
    binaryName: "geo",
    envVar: "GEO_BINARY_PATH",
    env: {},
    platform: "win32",
    arch: "x64",
  });
  assert.equal(win.ok, false);
  assert.match(win.message, /WSL2/);
  assert.match(win.message, /https:\/\/mcp\.geometer\.dev\/mcp/);
});

test("resolveBinary returns clear remediation when optionalDependencies were skipped", () => {
  const skipped = resolveBinary({
    binaryName: "geo-verify",
    envVar: "GEO_VERIFY_BINARY_PATH",
    env: {},
    platform: "linux",
    arch: "x64",
    resolveFn: () => {
      throw new Error("MODULE_NOT_FOUND");
    },
  });
  assert.equal(skipped.ok, false);
  assert.match(skipped.message, /@geometer\/cli-linux-x64/);
  assert.match(skipped.message, /--no-optional/);
});

test("bin/geo.js never writes diagnostic errors to stdout (keeps MCP JSON-RPC stdout clean)", () => {
  const res = spawnSync(process.execPath, [resolve(pkgRoot, "bin/geo.js"), "--version"], {
    env: { ...process.env, GEO_BINARY_PATH: "/nonexistent/geo-binary" },
    encoding: "utf8",
  });
  assert.equal(res.status, 2);
  assert.equal(res.stdout, "", "stdout must remain completely empty on launcher errors");
  assert.match(res.stderr, /GEO_BINARY_PATH does not exist/);
});

test("bin/geo.js verify-pack dispatches cleanly to the bundled geo-verify binary", () => {
  const res = spawnSync(process.execPath, [resolve(pkgRoot, "bin/geo.js"), "verify-pack", "--help"], {
    env: { ...process.env, GEO_VERIFY_BINARY_PATH: "/nonexistent/geo-verify-binary" },
    encoding: "utf8",
  });
  assert.equal(res.status, 2);
  assert.equal(res.stdout, "");
  assert.match(res.stderr, /GEO_VERIFY_BINARY_PATH does not exist/);
});

test("sync-versions.mjs --check fails loudly on stale staged notices or host binaries", () => {
  const tmpRoot = mkdtempSync(resolve(tmpdir(), "geo-sync-versions-test-"));
  const syncScript = resolve(pkgRoot, "scripts/sync-versions.mjs");
  const version = "0.2.5";
  const platforms = ["darwin-arm64", "darwin-x64", "linux-x64", "linux-arm64"];
  const hostPlat = `${process.platform}-${process.arch}`;

  try {
    writeFileSync(
      resolve(tmpRoot, "package.json"),
      JSON.stringify(
        {
          name: "@geometer/cli",
          version,
          optionalDependencies: Object.fromEntries(platforms.map((p) => [`@geometer/cli-${p}`, version])),
        },
        null,
        2,
      ),
    );
    for (const p of platforms) {
      const dir = resolve(tmpRoot, "platforms", p);
      mkdirSync(dir, { recursive: true });
      writeFileSync(
        resolve(dir, "package.json"),
        JSON.stringify({ name: `@geometer/cli-${p}`, version }, null, 2),
      );
    }

    // 1. Clean unstaged tree passes.
    let res = spawnSync(process.execPath, [syncScript, "--check", "--root", tmpRoot], { encoding: "utf8" });
    assert.equal(res.status, 0, res.stderr);

    // 2. Stale 0.2.4 THIRD_PARTY_NOTICES.txt fails loudly.
    const hostDir = resolve(tmpRoot, "platforms", hostPlat);
    writeFileSync(resolve(hostDir, "THIRD_PARTY_NOTICES.txt"), "Geometer 0.2.4: third-party notices\n");
    res = spawnSync(process.execPath, [syncScript, "--check", "--root", tmpRoot], { encoding: "utf8" });
    assert.equal(res.status, 1);
    assert.match(res.stderr, /THIRD_PARTY_NOTICES\.txt is for version 0\.2\.4, expected 0\.2\.5/);

    // 3. Matching notice + stale 0.2.4 host binary fails loudly.
    writeFileSync(resolve(hostDir, "THIRD_PARTY_NOTICES.txt"), "Geometer 0.2.5: third-party notices\n");
    if (platforms.includes(hostPlat)) {
      const binDir = resolve(hostDir, "bin");
      mkdirSync(binDir, { recursive: true });
      const fakeGeo = resolve(binDir, "geo");
      writeFileSync(fakeGeo, "#!/bin/sh\necho 'geo 0.2.4'\n");
      chmodSync(fakeGeo, 0o755);
      res = spawnSync(process.execPath, [syncScript, "--check", "--root", tmpRoot], { encoding: "utf8" });
      assert.equal(res.status, 1);
      assert.match(res.stderr, /reports version 0\.2\.4, expected 0\.2\.5/);

      // 4. Matching host binary + matching notice passes.
      writeFileSync(fakeGeo, "#!/bin/sh\necho 'geo 0.2.5'\n");
      chmodSync(fakeGeo, 0o755);
      res = spawnSync(process.execPath, [syncScript, "--check", "--root", tmpRoot], { encoding: "utf8" });
      assert.equal(res.status, 0, res.stderr);
    }
  } finally {
    rmSync(tmpRoot, { recursive: true, force: true });
  }
});
