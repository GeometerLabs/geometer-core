#!/usr/bin/env node
/**
 * CLI entrypoint for `geo-verify` (via `@geometer/cli`).
 * Offline cryptographic receipt and evidence pack verifier.
 *
 * Licensed under the Apache License, Version 2.0.
 */

"use strict";

const { runBinary } = require("../lib/resolve-binary.js");

runBinary({
  binaryName: "geo-verify",
  envVar: "GEO_VERIFY_BINARY_PATH",
});
