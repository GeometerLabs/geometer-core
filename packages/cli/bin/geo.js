#!/usr/bin/env node
/**
 * Single default CLI entrypoint for `@geometer/cli` (`npx -y @geometer/cli ...`).
 *
 * Keeping a single `bin` entry (`"geo"`) in package.json ensures `npx -y @geometer/cli mcp serve`
 * and `npx -y @geometer/cli --version` always resolve directly without npm's multi-bin ambiguity.
 *
 * Subcommand convenience:
 *   - `geo verify-pack ...` / `geo geo-verify ...` dispatches to the bundled `geo-verify` binary.
 *   - All other invocations dispatch directly to the bundled `geo` binary with clean MCP stdio.
 *
 * Licensed under the Apache License, Version 2.0.
 */

"use strict";

const { runBinary } = require("../lib/resolve-binary.js");

const firstArg = process.argv[2];
if (firstArg === "verify-pack" || firstArg === "geo-verify") {
  runBinary({
    binaryName: "geo-verify",
    envVar: "GEO_VERIFY_BINARY_PATH",
    args: process.argv.slice(3),
  });
} else {
  runBinary({
    binaryName: "geo",
    envVar: "GEO_BINARY_PATH",
  });
}
