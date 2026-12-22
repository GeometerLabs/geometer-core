#!/usr/bin/env node
/**
 * CLI entrypoint for `geo` (via `@geometer/cli`).
 * Supports `npx -y @geometer/cli mcp serve`, `geo check`, `geo bench`,
 * `geo review export`, and `geo improve`.
 *
 * Licensed under the Apache License, Version 2.0.
 */

"use strict";

const { runBinary } = require("../lib/resolve-binary.js");

runBinary({
  binaryName: "geo",
  envVar: "GEO_BINARY_PATH",
});
