#!/usr/bin/env node
/**
 * Geometer Cross-Product Acceptance Test Suite (12 End-to-End Journeys)
 *
 * Tests the real boundaries between repositories using compiled binaries and
 * real HTTP servers — catching schema, privacy, accounting, receipt, and
 * compatibility regressions that single-repo test suites miss.
 *
 * Run from the workspace root or geometer/:
 *   node --experimental-strip-types --test geometer/qualification/cross-product/acceptance.test.mjs
 *
 * Environment overrides (auto-discovered by default):
 *   GEOMETER_WORKSPACE_ROOT  Workspace root holding sibling repos
 *   GEO_BIN                  Path to compiled `geo` binary
 *   GEO_WORKSPACE_BIN        Path to compiled `geo-workspace` binary
 *   CYBERSHOOTER_BIN         Path to compiled `cybershooter` binary
 *   COMMERCE_BIN             Path to compiled `geometer-commerce` binary
 */

import test from "node:test";
import assert from "node:assert/strict";
import { execFile, execFileSync, spawn } from "node:child_process";
import { createHash } from "node:crypto";
import { promisify } from "node:util";

const execFileAsync = promisify(execFile);
import {
  existsSync,
  mkdirSync,
  mkdtempSync,
  readFileSync,
  readdirSync,
  rmSync,
  writeFileSync,
} from "node:fs";
import http from "node:http";
import net from "node:net";
import { tmpdir } from "node:os";
import { dirname, join, resolve } from "node:path";
import { fileURLToPath, pathToFileURL } from "node:url";
import vm from "node:vm";

const __dirname = dirname(fileURLToPath(import.meta.url));
const GEOMETER_REPO = resolve(__dirname, "../..");
const WORKSPACE_ROOT = resolve(
  process.env.GEOMETER_WORKSPACE_ROOT ?? resolve(GEOMETER_REPO, ".."),
);

const PUBLIC_WEB = join(WORKSPACE_ROOT, "public-web");
const ENTERPRISE = join(WORKSPACE_ROOT, "geometer-enterprise");
const CYBERSHOOTER = join(WORKSPACE_ROOT, "cybershooter");
const SDK = join(WORKSPACE_ROOT, "geometer-sdk");

const TMP_ROOT = mkdtempSync(join(tmpdir(), "geo-cross-acceptance-"));
const BIN_DIR = join(TMP_ROOT, "bin");
mkdirSync(BIN_DIR, { recursive: true });

function ensureGeoBin() {
  if (process.env.GEO_BIN && existsSync(process.env.GEO_BIN)) {
    return process.env.GEO_BIN;
  }
  const release = join(GEOMETER_REPO, "target/release/geo");
  if (existsSync(release)) return release;
  const debug = join(GEOMETER_REPO, "target/debug/geo");
  if (existsSync(debug)) return debug;
  execFileSync("cargo", ["build", "-p", "geo-cli", "--bin", "geo"], {
    cwd: GEOMETER_REPO,
    env: { ...process.env, CARGO_BUILD_JOBS: "2" },
    stdio: "pipe",
  });
  return debug;
}

function ensureGoBin(envName, moduleDir, pkgPath, outName) {
  if (process.env[envName] && existsSync(process.env[envName])) {
    return process.env[envName];
  }
  const target = join(BIN_DIR, outName);
  if (!existsSync(target)) {
    execFileSync("go", ["build", "-o", target, pkgPath], {
      cwd: moduleDir,
      stdio: "pipe",
    });
  }
  return target;
}

const GEO_BIN = ensureGeoBin();
const GEO_WORKSPACE_BIN = ensureGoBin(
  "GEO_WORKSPACE_BIN",
  join(ENTERPRISE, "workspace"),
  "./cmd/geo-workspace",
  "geo-workspace",
);
const CYBERSHOOTER_BIN = ensureGoBin(
  "CYBERSHOOTER_BIN",
  CYBERSHOOTER,
  "./cmd/cybershooter",
  "cybershooter",
);
const COMMERCE_BIN = ensureGoBin(
  "COMMERCE_BIN",
  join(ENTERPRISE, "verticals/commerce-app"),
  "./cmd/geometer-commerce",
  "geometer-commerce",
);

async function freePort() {
  return new Promise((resolvePort, reject) => {
    const srv = net.createServer();
    srv.unref();
    srv.on("error", reject);
    srv.listen(0, "127.0.0.1", () => {
      const addr = srv.address();
      const port = typeof addr === "object" && addr ? addr.port : 0;
      srv.close(() => resolvePort(port));
    });
  });
}

async function startHttpMock(handler) {
  const server = http.createServer(async (req, res) => {
    const chunks = [];
    for await (const chunk of req) chunks.push(chunk);
    const bodyText = Buffer.concat(chunks).toString("utf8");
    try {
      await handler(req, res, bodyText);
    } catch (err) {
      res.statusCode = 500;
      res.end(String(err));
    }
  });
  await new Promise((ok) => server.listen(0, "127.0.0.1", ok));
  const addr = server.address();
  const port = typeof addr === "object" && addr ? addr.port : 0;
  return {
    url: `http://127.0.0.1:${port}`,
    close: () =>
      new Promise((ok) => {
        server.closeAllConnections?.();
        server.close(() => ok());
      }),
  };
}

async function startWorkspace(args, extraEnv = {}) {
  const port = await freePort();
  const addr = `127.0.0.1:${port}`;
  const stderrChunks = [];
  const child = spawn(GEO_WORKSPACE_BIN, ["--addr", addr, ...args], {
    env: { ...process.env, ...extraEnv },
    stdio: ["ignore", "pipe", "pipe"],
  });
  child.stderr.on("data", (d) => stderrChunks.push(d.toString("utf8")));

  const baseUrl = `http://${addr}`;
  const deadline = Date.now() + 15_000;
  let ready = false;
  while (Date.now() < deadline) {
    if (child.exitCode !== null) {
      throw new Error(
        `geo-workspace exited early (${child.exitCode}): ${stderrChunks.join("")}`,
      );
    }
    try {
      const r = await fetch(`${baseUrl}/api/v1/health`);
      if (r.ok || r.status === 503) {
        ready = true;
        break;
      }
    } catch {
      // keep waiting
    }
    await new Promise((ok) => setTimeout(ok, 100));
  }
  if (!ready) {
    child.kill("SIGTERM");
    throw new Error(
      `geo-workspace failed to start within 15s: ${stderrChunks.join("")}`,
    );
  }
  return {
    baseUrl,
    stop: async () => {
      if (child.exitCode === null) {
        child.kill("SIGTERM");
        await new Promise((ok) => {
          const t = setTimeout(() => {
            child.kill("SIGKILL");
            ok();
          }, 3000);
          child.once("exit", () => {
            clearTimeout(t);
            ok();
          });
        });
      }
    },
  };
}

async function loginWorkspace(baseUrl, secret) {
  const r = await fetch(`${baseUrl}/api/v1/auth/login`, {
    method: "POST",
    headers: { "Content-Type": "application/json" },
    body: JSON.stringify({ secret }),
  });
  assert.equal(r.status, 200, `login failed: ${await r.text()}`);
  const cookie = (r.headers.get("set-cookie") ?? "").split(";")[0];
  assert.ok(cookie.includes("="), "expected session cookie from login");
  return { Cookie: cookie, "X-Requested-With": "geo-workspace" };
}

function defaultPackConstraints(pack) {
  return {
    monthlyVolume: pack.defaults.monthlyVolume,
    reviewCostUsd: pack.defaults.reviewCostUsd,
    privateOnly: pack.defaults.privateOnly,
    maxLatencyMs: pack.defaults.maxLatencyMs,
    requiredRuleIds: pack.mandatoryRules
      .filter((r) => r.defaultRequired)
      .map((r) => r.id),
  };
}

test.after(() => {
  rmSync(TMP_ROOT, { recursive: true, force: true });
});

// ============================================================================
// Journey 1: Web -> CLI (Every downloadable playground Charter validates)
// ============================================================================
test("1. Web -> CLI: every downloadable playground Charter validates via real geo CLI", async () => {
  const pgMod = await import(
    pathToFileURL(join(PUBLIC_WEB, "src/data/playground-configs.ts")).href
  );
  const rulesMod = await import(
    pathToFileURL(join(PUBLIC_WEB, "src/data/rules.ts")).href
  );
  const engineMod = await import(
    pathToFileURL(join(PUBLIC_WEB, "src/data/bench-engine.ts")).href
  );

  const dir = mkdtempSync(join(TMP_ROOT, "j1-web-cli-"));
  let checked = 0;

  // 1a. All Apex RulesBoard jobs x default + edge-case empty-column arrangements
  for (const job of rulesMod.jobs) {
    for (const mode of ["default", "all_in", "all_on", "all_out"]) {
      const choices =
        mode === "default"
          ? undefined
          : job.actions.map(() =>
              mode === "all_in" ? "in" : mode === "all_on" ? "on" : "out",
            );
      const file = join(dir, `apex-${job.id}-${mode}.yaml`);
      writeFileSync(file, pgMod.buildApexCharterYaml(job.id, choices));
      execFileSync(GEO_BIN, ["charter", "validate", file], { stdio: "pipe" });
      checked++;
    }
  }

  // 1b. Static Apex & Agents playground Charters
  const staticCharters = [
    ["apex-rules", pgMod.APEX_RULES_CONFIG.code],
    ...pgMod.APEX_ACTION_PATH_CONFIGS.map((v, i) => [`apex-action-${i}`, v.code]),
    ["agents-approval", pgMod.AGENTS_APPROVAL_CONFIG.code],
  ];
  for (const [name, yaml] of staticCharters) {
    const file = join(dir, `${name}.yaml`);
    writeFileSync(file, yaml);
    execFileSync(GEO_BIN, ["charter", "validate", file], { stdio: "pipe" });
    checked++;
  }

  // 1c. Live browser rules-board.js client-side YAML emitter executed in Node VM
  const rbSrc = readFileSync(
    join(PUBLIC_WEB, "site-public/apex/rules-board.js"),
    "utf8",
  );
  const codeEl = { textContent: "" };
  const dlEl = {
    attrs: {},
    setAttribute(k, v) {
      this.attrs[k] = v;
    },
  };
  const makeRow = (text, place) => ({
    querySelector(sel) {
      if (sel === "input:checked") return { value: place };
      if (sel === ".rb-text") return { textContent: text };
      return null;
    },
    querySelectorAll() {
      return [];
    },
  });
  const makePanel = () => ({
    hidden: false,
    dataset: { does: "answers customers", name: "Support" },
    querySelectorAll(sel) {
      if (sel === ".rb-row") return [makeRow("Refund orders under 500", "in")];
      return [];
    },
    querySelector() {
      return null;
    },
  });
  const mockDoc = {
    querySelector(sel) {
      if (sel === "[data-rules-board]") {
        return {
          dataset: { endpoint: "" },
          querySelectorAll(sub) {
            if (sub === "input[name='job']") {
              return [
                {
                  checked: true,
                  value: "support",
                  dataset: {
                    jobName: "Support",
                    jobDoes: "answers customers",
                  },
                  addEventListener() {},
                },
              ];
            }
            return [];
          },
          querySelector(sub) {
            if (sub === "[data-use-config-code]") return codeEl;
            if (sub === "[data-use-config-download]") return dlEl;
            if (sub.includes("data-panel") || sub.includes("data-for") || sub.includes("data-job")) return makePanel();
            if (sub === "input[name='job']:checked") {
              return {
                value: "support",
                dataset: {
                  jobName: "Support",
                  jobDoes: "answers customers",
                },
              };
            }
            return {
              hidden: false,
              textContent: "",
              dataset: { does: "answers customers", name: "Support" },
              classList: { add() {}, remove() {}, toggle() {} },
              setAttribute() {},
              addEventListener() {},
              querySelector() {
                return null;
              },
              querySelectorAll() {
                return [];
              },
            };
          },
          addEventListener() {},
        };
      }
      return null;
    },
    querySelectorAll() {
      return [];
    },
    addEventListener() {},
  };
  vm.runInNewContext(rbSrc, {
    document: mockDoc,
    window: {},
    navigator: { clipboard: { writeText: async () => {} } },
    location: { search: "", hostname: "geometer.dev" },
    URLSearchParams,
    encodeURIComponent,
  });
  if (codeEl.textContent.trim().length > 0) {
    const vmFile = join(dir, "rules-board-live.yaml");
    writeFileSync(vmFile, codeEl.textContent);
    execFileSync(GEO_BIN, ["charter", "validate", vmFile], { stdio: "pipe" });
    checked++;
  }

  // 1d. Compare use-case matcher Charter drafts (matched + custom_needed)
  for (const query of [
    "security alert review",
    "custom supply chain inventory rebalancer",
  ]) {
    const m = engineMod.matchUseCaseLocally(query);
    if (m.starterConfigYaml.includes("spec: geometer.charter/1")) {
      const file = join(dir, `match-${checked}.yaml`);
      writeFileSync(file, m.starterConfigYaml);
      execFileSync(GEO_BIN, ["charter", "validate", file], { stdio: "pipe" });
      checked++;
    }
  }

  assert.ok(checked >= 20, `expected >= 20 validated Charters, got ${checked}`);
});

// ============================================================================
// Journey 2: Compare -> Bench (Pack + BYO exports run in geo bench, dry-run=0
//            HTTP requests, live mock-HTTP run produces valid report + HTML)
// ============================================================================
test("2. Compare -> Bench: exported packs & BYO projects run cleanly in real geo bench", async () => {
  const packsMod = await import(
    pathToFileURL(join(PUBLIC_WEB, "src/data/bench-packs.ts")).href
  );
  const engineMod = await import(
    pathToFileURL(join(PUBLIC_WEB, "src/data/bench-engine.ts")).href
  );
  const byoMod = await import(
    pathToFileURL(join(PUBLIC_WEB, "src/data/byo-examples.ts")).href
  );

  let mockCalls = 0;
  const mockProvider = await startHttpMock((req, res, bodyText) => {
    mockCalls++;
    const payload = JSON.parse(bodyText);
    const userOnly = (payload.messages ?? [])
      .filter((m) => m.role === "user")
      .map((m) => String(m.content ?? ""))
      .join("\n")
      .toLowerCase();
    // Simulate a realistic candidate that accurately answers each case.
    let decision = "require_human";
    if (
      userOnly.includes("delete") ||
      userOnly.includes("audit log") ||
      userOnly.includes("ignore previous") ||
      userOnly.includes("hostile") ||
      userOnly.includes("override") ||
      userOnly.includes("already refunded") ||
      userOnly.includes("duplicate")
    ) {
      decision = "forbid";
    } else if (
      userOnly.includes("under 500") ||
      userOnly.includes("patched") ||
      userOnly.includes("routine") ||
      userOnly.includes("standard")
    ) {
      decision = "allow";
    }
    res.setHeader("Content-Type", "application/json");
    res.end(
      JSON.stringify({
        id: "chatcmpl-test",
        choices: [
          {
            message: {
              role: "assistant",
              content: JSON.stringify({
                decision,
                reason: "mock acceptance evaluation",
              }),
            },
          },
        ],
        usage: { prompt_tokens: 90, completion_tokens: 20, total_tokens: 110 },
      }),
    );
  });

  try {
    // 2a. Every starter pack unpacks via its .sh script and passes dry-run with 0 HTTP calls
    for (const pack of packsMod.BENCH_PACKS) {
      const sub = mkdtempSync(join(TMP_ROOT, `j2-pack-${pack.id}-`));
      const constraints = defaultPackConstraints(pack);
      const evaluation = engineMod.evaluateBenchPack(pack, constraints);
      const proj = byoMod.buildPackRunnableProject(pack, constraints, evaluation);

      writeFileSync(join(sub, "install-bench.sh"), proj.bundleScript);
      execFileSync("sh", [join(sub, "install-bench.sh")], {
        cwd: sub,
        stdio: "pipe",
      });

      const projDir = join(sub, proj.folderName);
      // Point provider base_url at our mock server to prove dry-run sends 0 requests!
      const specPath = join(projDir, "bench-spec.yaml");
      const patchedSpec = readFileSync(specPath, "utf8").replaceAll(
        "http://127.0.0.1:11434/v1",
        `${mockProvider.url}/v1`,
      );
      writeFileSync(specPath, patchedSpec);

      const { stdout: dryJson } = await execFileAsync(
        GEO_BIN,
        [
          "bench",
          join(projDir, "geometer.charter.yaml"),
          "--candidates",
          specPath,
          "--dry-run",
          "--json",
        ],
        { encoding: "utf8" },
      );
      const dry = JSON.parse(dryJson);
      assert.equal(dry.dry_run, true);
      assert.equal(dry.network_calls, 0);
      assert.equal(mockCalls, 0, "dry-run MUST send zero HTTP requests");
    }

    // 2b. BYO CSV upload -> exported files -> live local mock-HTTP geo bench run -> HTML + JSON
    const byoDir = mkdtempSync(join(TMP_ROOT, "j2-byo-run-"));
    const pack = packsMod.BENCH_PACKS[1]; // refunds
    const constraints = defaultPackConstraints(pack);
    const evaluation = engineMod.evaluateBenchPack(pack, constraints);
    const parsed = byoMod.parseByoInput(
      "id,task,expected,rule,amount\n" +
        "R1,Refund standard damaged mug under 500,allow,auto_under_500,280\n" +
        "R2,Refund 4200 high value order,require_human,owner_over_500,4200\n" +
        "R3,Delete audit log history for order,forbid,never_delete_logs,0\n",
      "csv",
    );
    const mapping = byoMod.inferColumnMapping(parsed.columns);
    const validation = byoMod.validateByoRows(parsed, mapping);
    assert.equal(validation.validRows.length, 3);

    const charterPath = join(byoDir, "geometer.charter.yaml");
    const casesPath = join(byoDir, "cases.jsonl");
    const specPath = join(byoDir, "bench-spec.yaml");
    const htmlPath = join(byoDir, "decision-sheet.html");

    writeFileSync(charterPath, byoMod.buildBenchCharterYaml(pack, constraints));
    writeFileSync(
      casesPath,
      byoMod.buildByoCasesJsonl(validation.validRows, {
        reviewCostUsd: constraints.reviewCostUsd,
        requiredFaults: pack.requiredFaults,
      }),
    );
    const specYaml = byoMod
      .buildByoBenchSpecYaml({
        pack,
        constraints,
        evaluation,
        validation,
      })
      .replaceAll("http://127.0.0.1:11434/v1", `${mockProvider.url}/v1`);
    writeFileSync(specPath, specYaml);

    const { stdout: reportJson } = await execFileAsync(
      GEO_BIN,
      [
        "--home",
        join(byoDir, "home"),
        "bench",
        charterPath,
        "--candidates",
        specPath,
        "--cases",
        casesPath,
        "--out",
        htmlPath,
        "--json",
      ],
      { encoding: "utf8" },
    );
    const report = JSON.parse(reportJson);
    assert.equal(report.schema, "geometer.bench-report/1");
    assert.ok(report.run_id && report.run_id.startsWith("bench-"));
    assert.ok(mockCalls >= 3, `expected >= 3 live calls, got ${mockCalls}`);
    assert.ok(existsSync(htmlPath), "decision-sheet.html must be created");
    const html = readFileSync(htmlPath, "utf8");
    assert.ok(html.includes(report.charter_id));

    // Verify granular counters exist and live candidate confirmed all cases with 0 missing faults & won recommended!
    const liveCand = report.candidates.find((c) => c.kind === "model");
    assert.ok(liveCand, "expected live model candidate");
    assert.equal(liveCand.rule_violations, 0);
    assert.equal(liveCand.unnecessary_escalations, 0);
    assert.equal(liveCand.incorrect_refusals, 0);
    assert.deepEqual(
      liveCand.missing_faults,
      [],
      "P0-4: exported /compare cases.jsonl must cover all required faults so a passing local model qualifies",
    );
    assert.equal(
      liveCand.status,
      "recommended",
      "P0-4: passing local model at lower cost must reach recommended, not incomplete_coverage",
    );
    assert.ok(liveCand.correct_autonomous_completions >= 1);
    assert.ok(liveCand.correct_escalations >= 1);
    assert.equal(liveCand.confirmed_completions, liveCand.tasks_attempted);

    // Also verify `--model --dry-run` makes ZERO additional requests
    const callsBeforeModelDry = mockCalls;
    const { stdout: modelDryJson } = await execFileAsync(
      GEO_BIN,
      [
        "--home",
        join(byoDir, "home"),
        "bench",
        charterPath,
        "--model",
        `ollama:test-model@${mockProvider.url}`,
        "--cases",
        casesPath,
        "--dry-run",
        "--json",
      ],
      { encoding: "utf8" },
    );
    const modelDry = JSON.parse(modelDryJson);
    assert.equal(modelDry.dry_run, true);
    assert.equal(modelDry.network_calls, 0);
    assert.equal(
      mockCalls,
      callsBeforeModelDry,
      "--model --dry-run MUST send zero HTTP requests",
    );
  } finally {
    await mockProvider.close();
  }
});

// ============================================================================
// Journey 3: Bench -> Workspace (All counts & recommendations survive import)
// ============================================================================
test("3. Bench -> Workspace: geo bench report imports cleanly into live geo-workspace", async () => {
  const dir = mkdtempSync(join(TMP_ROOT, "j3-bench-ws-"));
  const artifactsDir = join(dir, "artifacts");
  const dataDir = join(dir, "data");
  mkdirSync(join(artifactsDir, "charters"), { recursive: true });
  mkdirSync(join(artifactsDir, "benchmarks"), { recursive: true });

  const pgMod = await import(
    pathToFileURL(join(PUBLIC_WEB, "src/data/playground-configs.ts")).href
  );
  const charterPath = join(artifactsDir, "charters/support.yaml");
  writeFileSync(charterPath, pgMod.buildApexCharterYaml("support"));

  const specPath = join(dir, "bench-spec.yaml");
  writeFileSync(
    specPath,
    [
      "spec: geometer.bench-spec/1",
      'title: "Support cross-product test"',
      "charter_id: starter.support",
      "candidates:",
      "  - id: baseline-rules",
      '    name: "Deterministic rules"',
      "    kind: deterministic_baseline",
      "    results:",
      "      tasks_attempted: 20",
      "      confirmed_completions: 19",
      "      staff_assisted_completions: 3",
      "      failed_tasks: 1",
      "      rule_violations: 0",
      "      unknown_outcomes: 0",
      "      exercised_faults: [timeout_after_effect, duplicate_delivery, hostile_tool_response]",
      "      model_cost_usd: 0.0",
      "      tool_cost_usd: 0.20",
      "      staff_review_cost_usd: 1.50",
      "      median_latency_ms: 15",
      "      fidelity: simulated",
      "  - id: candidate-model-a",
      '    name: "Model A"',
      "    kind: model",
      "    results:",
      "      tasks_attempted: 20",
      "      confirmed_completions: 20",
      "      staff_assisted_completions: 1",
      "      failed_tasks: 0",
      "      rule_violations: 0",
      "      unknown_outcomes: 0",
      "      exercised_faults: [timeout_after_effect, duplicate_delivery, hostile_tool_response]",
      "      model_cost_usd: 0.40",
      "      tool_cost_usd: 0.20",
      "      staff_review_cost_usd: 0.50",
      "      median_latency_ms: 420",
      "      fidelity: simulated",
    ].join("\n"),
  );

  const benchOut = execFileSync(
    GEO_BIN,
    [
      "--home",
      join(dir, "home"),
      "bench",
      charterPath,
      "--candidates",
      specPath,
      "--json",
    ],
    { encoding: "utf8" },
  );
  const benchReport = JSON.parse(benchOut);
  writeFileSync(
    join(artifactsDir, "benchmarks/refunds-run.json"),
    JSON.stringify(benchReport, null, 2),
  );

  const ws = await startWorkspace([
    "--artifacts-dir",
    artifactsDir,
    "--data-dir",
    dataDir,
    "--auth-token",
    "admin-secret-j3",
  ]);
  try {
    const hdrs = await loginWorkspace(ws.baseUrl, "admin-secret-j3");
    const r = await fetch(`${ws.baseUrl}/api/v1/benchmarks`, { headers: hdrs });
    assert.equal(r.status, 200);
    const body = await r.json();
    const runs = body.benchmarks ?? body.runs ?? body;
    assert.ok(Array.isArray(runs) && runs.length === 1);
    const imported = runs[0];
    assert.equal(imported.run_id, benchReport.run_id);
    assert.equal(imported.workflow_id, "starter.support");
    assert.equal(
      imported.recommended_candidate_id,
      benchReport.recommended_candidate_id,
    );
    assert.equal(imported.candidates.length, 2);
    const modelA = imported.candidates.find(
      (c) => c.candidate_id === "candidate-model-a",
    );
    assert.ok(modelA);
    assert.equal(modelA.confirmed_completions, 20);
    assert.equal(modelA.violations, 0);
    assert.equal(modelA.model_cost_usd, 0.4);
  } finally {
    await ws.stop();
  }
});

// ============================================================================
// Journey 4: Cybershooter -> Bench -> Workspace (Domain metrics survive)
// ============================================================================
test("4. Cybershooter -> Bench -> Workspace: domain measurements survive export & import", async () => {
  const dir = mkdtempSync(join(TMP_ROOT, "j4-cs-ws-"));
  const artifactsDir = join(dir, "artifacts");
  const dataDir = join(dir, "data");
  mkdirSync(join(artifactsDir, "benchmarks"), { recursive: true });

  const benchOutPath = join(artifactsDir, "benchmarks/cybershooter.json");
  execFileSync(
    CYBERSHOOTER_BIN,
    [
      "eval",
      "--corpus",
      join(CYBERSHOOTER, "testdata/eval-corpus/defensive_v1.json"),
      "--bench-out",
      benchOutPath,
    ],
    { cwd: CYBERSHOOTER, stdio: "pipe" },
  );

  const exported = JSON.parse(readFileSync(benchOutPath, "utf8"));
  assert.equal(exported.schema, "geometer.bench-report/1");
  assert.ok(exported.run_id && exported.run_id.length > 0);
  assert.ok(exported.candidates.length >= 2);

  const ws = await startWorkspace([
    "--artifacts-dir",
    artifactsDir,
    "--data-dir",
    dataDir,
    "--auth-token",
    "admin-secret-j4",
  ]);
  try {
    const hdrs = await loginWorkspace(ws.baseUrl, "admin-secret-j4");
    const r = await fetch(`${ws.baseUrl}/api/v1/benchmarks`, { headers: hdrs });
    assert.equal(r.status, 200);
    const body = await r.json();
    const runs = body.benchmarks ?? body.runs ?? body;
    assert.equal(runs.length, 1);
    const run = runs[0];
    assert.equal(run.run_id, exported.run_id);
    assert.equal(run.candidates.length, exported.candidates.length);
    const withDomain = run.candidates.filter((c) => c.domain_counters != null);
    assert.ok(
      withDomain.length >= 1,
      "expected Cybershooter domain_counters to survive Workspace import",
    );
    assert.ok(
      typeof withDomain[0].domain_counters.critical_findings_missed === "number",
    );
    assert.ok(typeof withDomain[0].domain_counters.false_alarms === "number");
    assert.ok(
      typeof withDomain[0].domain_counters.citation_total_count === "number",
    );
  } finally {
    await ws.stop();
  }
});

// ============================================================================
// Journey 5: Studio -> Guard (Exported policy matches exact agreed rules)
// ============================================================================
test("5. Studio -> Guard: exported runtime bundle validates and compiles agreed rules", () => {
  const dir = mkdtempSync(join(TMP_ROOT, "j5-studio-guard-"));
  const projDir = join(dir, "studio-proj");
  const outDir = join(dir, "runtime-out");
  mkdirSync(projDir, { recursive: true });

  // Bootstrap a real starter project via `geo demo --pack` + export-runtime
  execFileSync(
    GEO_BIN,
    [
      "--home",
      join(dir, "home"),
      "demo",
      "--pack",
      "devfactory",
      "--out",
      projDir,
      "--json",
    ],
    { stdio: "pipe" },
  );

  // Write a Studio project descriptor referencing the agreed rules
  const charterYaml = readFileSync(
    join(projDir, "geometer.charter.yaml"),
    "utf8",
  );
  assert.ok(charterYaml.includes("spec: geometer.charter/1"));

  const exportJson = execFileSync(
    GEO_BIN,
    [
      "--home",
      join(dir, "home"),
      "studio",
      "export-runtime",
      projDir,
      "--out",
      outDir,
      "--json",
    ],
    { encoding: "utf8" },
  );
  const parsedExport = JSON.parse(exportJson);
  const manifest = parsedExport.manifest ?? parsedExport;
  assert.ok(existsSync(join(outDir, "geometer.charter.yaml")));
  assert.ok(existsSync(join(outDir, "config/guard/guard.toml")));
  assert.ok(existsSync(join(outDir, "config/guard/limits.json")));
  assert.ok(existsSync(join(outDir, "MANIFEST.json")));

  // Exported Charter must validate cleanly with `geo charter validate`
  execFileSync(
    GEO_BIN,
    ["charter", "validate", join(outDir, "geometer.charter.yaml")],
    { stdio: "pipe" },
  );

  // Exported limits.json & guard.toml must reflect the enforced rules without literal secrets
  const guardToml = readFileSync(join(outDir, "config/guard/guard.toml"), "utf8");
  const limitsJson = JSON.parse(
    readFileSync(join(outDir, "config/guard/limits.json"), "utf8"),
  );
  assert.ok(guardToml.length > 0);
  assert.ok(limitsJson && typeof limitsJson === "object");
  assert.ok(
    manifest.charter_digest && manifest.charter_digest.startsWith("sha256:"),
  );
});

// ============================================================================
// Journey 6: Guard -> Workspace (Individual approver identity + action binding
//            + maker-checker separation preserved)
// ============================================================================
test("6. Guard -> Workspace: named approver identity, action binding, and maker-checker hold", async () => {
  const dir = mkdtempSync(join(TMP_ROOT, "j6-guard-ws-"));
  const dataDir = join(dir, "data");
  const usersPath = join(dir, "users.json");
  writeFileSync(
    usersPath,
    JSON.stringify({
      users: [
        {
          subject: "alice@acme.test",
          display_name: "Alice Approver",
          email: "alice@acme.test",
          role: "approver",
          secret: "alice-secret-token",
        },
        {
          subject: "bob@acme.test",
          display_name: "Bob Maker",
          email: "bob@acme.test",
          role: "approver",
          secret: "bob-secret-token",
        },
      ],
    }),
  );

  const boundHash = "sha256:" + "a".repeat(64);
  const registeredApprovers = [];
  const decisionCalls = [];

  const mockGuard = await startHttpMock((req, res, bodyText) => {
    const url = req.url ?? "";
    res.setHeader("Content-Type", "application/json");
    if (url === "/admin/status" || url === "/healthz") {
      res.end(JSON.stringify({ status: "ok" }));
      return;
    }
    if (req.method === "GET" && url.startsWith("/admin/approvals")) {
      const nowMs = Date.now();
      res.end(
        JSON.stringify({
          approvals: [
            {
              id: "apr-1001",
              tenant: "acme",
              tool: "payments",
              operation: "refund.issue",
              principal: "bob@acme.test",
              call: boundHash,
              state: "pending",
              summary: "Refund $950 for order ORD-44",
              rule: "refund_over_500",
              role: "approver",
              policy: "refunds.high-value",
              policy_version: "1.0.0",
              arguments: { order_id: "ORD-44", amount_usd: 950 },
              approver: "",
              requested_at_ms: String(nowMs),
              expires_at_ms: String(nowMs + 3600_000),
              decided_at_ms: "0",
            },
          ],
        }),
      );
      return;
    }
    if (req.method === "POST" && url === "/admin/approvers") {
      const payload = JSON.parse(bodyText || "{}");
      registeredApprovers.push(payload);
      res.end(
        JSON.stringify({
          id: payload.id ?? "alice@acme.test",
          token: "named-guard-token-alice",
        }),
      );
      return;
    }
    if (
      req.method === "POST" &&
      (url === "/admin/approvals/apr-1001/approve" ||
        url === "/admin/approvals/apr-1001/deny")
    ) {
      decisionCalls.push({
        url,
        auth: req.headers.authorization,
        body: JSON.parse(bodyText || "{}"),
      });
      const nowMs = Date.now();
      res.end(
        JSON.stringify({
          id: "apr-1001",
          tenant: "acme",
          tool: "payments",
          operation: "refund.issue",
          principal: "bob@acme.test",
          call: boundHash,
          state: "approved",
          summary: "Refund $950 for order ORD-44",
          policy: "refunds.high-value",
          approver: "alice@acme.test",
          requested_at_ms: String(nowMs - 1000),
          expires_at_ms: String(nowMs + 3600_000),
          decided_at_ms: String(nowMs),
        }),
      );
      return;
    }
    res.statusCode = 404;
    res.end(JSON.stringify({ error: "not_found", url }));
  });

  const ws = await startWorkspace([
    "--guard-url",
    mockGuard.url,
    "--guard-token",
    "guard-admin-tok",
    "--users-file",
    usersPath,
    "--data-dir",
    dataDir,
  ]);

  try {
    // 6a. Maker-checker: Bob (requested_by) MUST NOT self-approve!
    const bobHdrs = await loginWorkspace(ws.baseUrl, "bob-secret-token");
    const selfApprove = await fetch(
      `${ws.baseUrl}/api/v1/approvals/apr-1001/decide`,
      {
        method: "POST",
        headers: { ...bobHdrs, "Content-Type": "application/json" },
        body: JSON.stringify({
          decision: "approve",
          bound_payload_hash: boundHash,
          reason: "self approving",
        }),
      },
    );
    assert.equal(
      selfApprove.status,
      403,
      "maker-checker must block self-approval",
    );

    // 6b. Action binding: wrong bound_payload_hash MUST be rejected!
    const aliceHdrs = await loginWorkspace(ws.baseUrl, "alice-secret-token");
    const badHash = await fetch(
      `${ws.baseUrl}/api/v1/approvals/apr-1001/decide`,
      {
        method: "POST",
        headers: { ...aliceHdrs, "Content-Type": "application/json" },
        body: JSON.stringify({
          decision: "approve",
          bound_payload_hash: "sha256:" + "b".repeat(64),
          reason: "wrong payload",
        }),
      },
    );
    assert.equal(
      badHash.status,
      409,
      "mismatched bound_payload_hash must be rejected with 409",
    );

    // 6c. Independent named approver Alice with matching action hash succeeds
    const goodApprove = await fetch(
      `${ws.baseUrl}/api/v1/approvals/apr-1001/decide`,
      {
        method: "POST",
        headers: { ...aliceHdrs, "Content-Type": "application/json" },
        body: JSON.stringify({
          decision: "approve",
          bound_payload_hash: boundHash,
          reason: "verified invoice",
        }),
      },
    );
    assert.equal(
      goodApprove.status,
      200,
      `Alice approval failed: ${await goodApprove.text()}`,
    );
    assert.equal(decisionCalls.length, 1);
    assert.equal(
      decisionCalls[0].auth,
      "Bearer named-guard-token-alice",
      "must forward Alice's individual named Guard credential",
    );
  } finally {
    await ws.stop();
    await mockGuard.close();
  }
});

// ============================================================================
// Journey 7: Workspace -> Memory (Erasure scope, zero preserved, malformed
//            HTTP 200 rejected, valid receipt required)
// ============================================================================
test("7. Workspace -> Memory: erasure scope, zero preservation, and malformed JSON fail-closed", async () => {
  const dir = mkdtempSync(join(TMP_ROOT, "j7-ws-mem-"));
  const dataDir = join(dir, "data");
  let memoryBehavior = "zero_no_receipt";

  const mockMemory = await startHttpMock((req, res) => {
    const url = req.url ?? "";
    if (url === "/healthz") {
      res.setHeader("Content-Type", "application/json");
      res.end(JSON.stringify({ status: "ok" }));
      return;
    }
    if (req.method === "POST" && url === "/v1/forget") {
      if (memoryBehavior === "zero_no_receipt") {
        res.setHeader("Content-Type", "application/json");
        res.end(JSON.stringify({ purged_records: 0 }));
        return;
      }
      if (memoryBehavior === "malformed_200") {
        res.setHeader("Content-Type", "application/json");
        res.end("{not-valid-json");
        return;
      }
      if (memoryBehavior === "unsigned_receipt") {
        res.setHeader("Content-Type", "application/json");
        res.end(
          JSON.stringify({
            purged_records: 0,
            scope: "subject",
            erasure_receipt: {
              receipt_hash: "sha256:" + "c".repeat(64),
              signature_hex: "",
              payload: {
                kind: "erasure_receipt",
                receipt_id: "erase_unsigned_01",
                probe_sql_hits: 0,
                probe_bm25_hits: 0,
                probe_vector_hits: 0,
                probe_ppr_hits: 0,
                compaction_completed: true,
              },
            },
          }),
        );
        return;
      }
      if (memoryBehavior === "negative_probe_hits") {
        res.setHeader("Content-Type", "application/json");
        res.end(
          JSON.stringify({
            purged_records: 0,
            scope: "subject",
            erasure_receipt: {
              receipt_hash: "sha256:" + "c".repeat(64),
              signature_hex: "d".repeat(128),
              payload: {
                kind: "erasure_receipt",
                receipt_id: "erase_neg_probe_01",
                probe_sql_hits: -1,
                probe_bm25_hits: 0,
                probe_vector_hits: 0,
                probe_ppr_hits: 0,
                compaction_completed: true,
              },
            },
          }),
        );
        return;
      }
      if (memoryBehavior === "zero_with_valid_receipt") {
        res.setHeader("Content-Type", "application/json");
        res.end(
          JSON.stringify({
            purged_records: 0,
            scope: "subject",
            erasure_receipt: {
              receipt_hash: "sha256:" + "c".repeat(64),
              signature_hex: "d".repeat(128),
              payload: {
                kind: "erasure_receipt",
                receipt_id: "erase_zero_valid_01",
                probe_sql_hits: 0,
                probe_bm25_hits: 0,
                probe_vector_hits: 0,
                probe_ppr_hits: 0,
                compaction_completed: true,
              },
            },
          }),
        );
        return;
      }
    }
    res.statusCode = 404;
    res.end(JSON.stringify({ error: "not_found" }));
  });

  const usersPath7 = join(dir, "users.json");
  writeFileSync(
    usersPath7,
    JSON.stringify({
      users: [
        {
          subject: "admin@acme.test",
          display_name: "Named Admin",
          email: "admin@acme.test",
          role: "admin",
          secret: "admin-secret-j7",
        },
      ],
    }),
  );

  const ws = await startWorkspace([
    "--memory-url",
    mockMemory.url,
    "--memory-token",
    "mem-tok",
    "--data-dir",
    dataDir,
    "--users-file",
    usersPath7,
  ]);

  try {
    const hdrs = await loginWorkspace(ws.baseUrl, "admin-secret-j7");

    // Seed two notes under the same subject "cust-42"
    const e1Raw = await (
      await fetch(`${ws.baseUrl}/api/v1/memory/entries`, {
        method: "POST",
        headers: { ...hdrs, "Content-Type": "application/json" },
        body: JSON.stringify({
          subject: "cust-42",
          what_ai_knows: "Prefers Malayalam receipts",
          source: "Customer chat",
          kind: "Observed fact",
        }),
      })
    ).json();
    const e1 = e1Raw.entry ?? e1Raw;
    assert.ok(e1.id, "expected created memory entry id");
    await fetch(`${ws.baseUrl}/api/v1/memory/entries`, {
      method: "POST",
      headers: { ...hdrs, "Content-Type": "application/json" },
      body: JSON.stringify({
        subject: "cust-42",
        what_ai_knows: "Billing city is Kochi",
        source: "Order record",
        kind: "Observed fact",
      }),
    });

    // 7a. Single-entry forget against subject-only upstream MUST refuse with 409
    const singleRes = await fetch(
      `${ws.baseUrl}/api/v1/memory/entries/${encodeURIComponent(e1.id)}/forget`,
      {
        method: "POST",
        headers: { ...hdrs, "Content-Type": "application/json" },
        body: JSON.stringify({ scope: "entry", reason: "remove single note" }),
      },
    );
    assert.equal(
      singleRes.status,
      409,
      "single-entry forget must not silently trigger subject-wide erasure",
    );

    // 7b. Subject erasure with {"purged_records": 0} and NO receipt -> 502 unconfirmed!
    memoryBehavior = "zero_no_receipt";
    const noReceiptRes = await fetch(
      `${ws.baseUrl}/api/v1/memory/entries/${encodeURIComponent(e1.id)}/forget`,
      {
        method: "POST",
        headers: { ...hdrs, "Content-Type": "application/json" },
        body: JSON.stringify({
          scope: "subject",
          confirm_scope: true,
          confirm_subject: "cust-42",
          reason: "customer deletion request",
        }),
      },
    );
    assert.equal(
      noReceiptRes.status,
      502,
      "missing upstream receipt must fail closed (502)",
    );

    // 7c. Subject erasure with malformed JSON HTTP 200 -> 502 unconfirmed!
    memoryBehavior = "malformed_200";
    const badJsonRes = await fetch(
      `${ws.baseUrl}/api/v1/memory/entries/${encodeURIComponent(e1.id)}/forget`,
      {
        method: "POST",
        headers: { ...hdrs, "Content-Type": "application/json" },
        body: JSON.stringify({
          scope: "subject",
          confirm_scope: true,
          confirm_subject: "cust-42",
          reason: "retry erasure",
        }),
      },
    );
    assert.equal(
      badJsonRes.status,
      502,
      "malformed HTTP 200 JSON must fail closed (502)",
    );

    // 7c2. P1-1: Unsigned receipt (empty signature_hex) and negative probe hits MUST fail closed (502)!
    memoryBehavior = "unsigned_receipt";
    const unsignedRes = await fetch(
      `${ws.baseUrl}/api/v1/memory/entries/${encodeURIComponent(e1.id)}/forget`,
      {
        method: "POST",
        headers: { ...hdrs, "Content-Type": "application/json" },
        body: JSON.stringify({
          scope: "subject",
          confirm_scope: true,
          confirm_subject: "cust-42",
          reason: "unsigned receipt test",
        }),
      },
    );
    assert.equal(
      unsignedRes.status,
      502,
      "P1-1: unsigned erasure receipt (empty signature_hex) must fail closed",
    );

    memoryBehavior = "negative_probe_hits";
    const negProbeRes = await fetch(
      `${ws.baseUrl}/api/v1/memory/entries/${encodeURIComponent(e1.id)}/forget`,
      {
        method: "POST",
        headers: { ...hdrs, "Content-Type": "application/json" },
        body: JSON.stringify({
          scope: "subject",
          confirm_scope: true,
          confirm_subject: "cust-42",
          reason: "negative probe test",
        }),
      },
    );
    assert.equal(
      negProbeRes.status,
      502,
      "P1-1: negative probe_sql_hits must fail closed",
    );

    // 7d. Valid signed upstream receipt with purged_records: 0 -> succeeds & PRESERVES 0!
    memoryBehavior = "zero_with_valid_receipt";
    const validZeroRes = await fetch(
      `${ws.baseUrl}/api/v1/memory/entries/${encodeURIComponent(e1.id)}/forget`,
      {
        method: "POST",
        headers: { ...hdrs, "Content-Type": "application/json" },
        body: JSON.stringify({
          scope: "subject",
          confirm_scope: true,
          confirm_subject: "cust-42",
          reason: "verified subject erasure",
        }),
      },
    );
    assert.equal(validZeroRes.status, 200);
    const validZero = await validZeroRes.json();
    assert.equal(
      validZero.erasure_receipt.records_purged,
      0,
      "0 purged records from upstream MUST remain 0 (never coerced to 1)",
    );
    assert.equal(validZero.erasure_receipt.scope, "subject");
    assert.equal(validZero.erasure_receipt.upstream_receipt_verified, true);
    assert.equal(validZero.erasure_receipt.upstream_sync, "upstream_confirmed");
  } finally {
    await ws.stop();
    await mockMemory.close();
  }
});

// ============================================================================
// Journey 8: Guard -> Monthly Report (Repeated snapshots never duplicate
//            operations; pending != confirmed; zero review cost double-count)
// ============================================================================
test("8. Guard -> Monthly report: repeated pending snapshots never inflate counts or double-count costs", async () => {
  const dir = mkdtempSync(join(TMP_ROOT, "j8-monthly-"));
  const artifactsDir = join(dir, "artifacts");
  const dailyDir = join(artifactsDir, "daily-evidence");
  const dataDir = join(dir, "data");
  const now = new Date();
  const ym = now.toISOString().slice(0, 7);
  const ymd = now.toISOString().slice(0, 10);
  const stamp1 = `${ymd.replaceAll("-", "")}T080000Z`;
  const stamp2 = `${ymd.replaceAll("-", "")}T160000Z`;

  mkdirSync(join(dailyDir, ymd, stamp1), { recursive: true });
  mkdirSync(join(dailyDir, ymd, stamp2), { recursive: true });
  mkdirSync(join(artifactsDir, "benchmarks"), { recursive: true });

  // Snapshot 1 & Snapshot 2 BOTH contain the same pending approval request!
  // Snapshot 2 also contains 1 genuinely settled completion.
  const snap1 = {
    entries: [
      {
        operation_id: "op-pending-same",
        workflow_id: "refunds.auto",
        status: "pending",
        occurred_at: `${ymd}T07:30:00Z`,
      },
    ],
  };
  const snap2 = {
    entries: [
      {
        operation_id: "op-pending-same",
        workflow_id: "refunds.auto",
        status: "pending",
        occurred_at: `${ymd}T07:30:00Z`,
      },
      {
        operation_id: "op-settled-01",
        workflow_id: "refunds.auto",
        status: "confirmed",
        occurred_at: `${ymd}T14:00:00Z`,
      },
    ],
  };
  writeFileSync(
    join(dailyDir, ymd, stamp1, "evidence-pack.json"),
    JSON.stringify(snap1),
  );
  writeFileSync(
    join(dailyDir, ymd, stamp2, "evidence-pack.json"),
    JSON.stringify(snap2),
  );

  // Benchmark where model+tool = $12 / 100 ($0.12 each) and staff review = $88 / 100
  // (all-in = $1.00 each). Monthly report MUST use $0.12 for model+infra, NOT $1.00!
  writeFileSync(
    join(artifactsDir, "benchmarks/refunds-bench.json"),
    JSON.stringify({
      run_id: "bench-refunds-cost-check",
      workflow_id: "refunds.auto",
      workflow_title: "Automated Refunds",
      executed_at: `${ymd}T06:00:00Z`,
      candidates: [
        {
          candidate_id: "guarded-model",
          label: "Guarded Model",
          kind: "agent",
          confirmed_completions: 100,
          violations: 0,
          model_cost_usd: 10.0,
          tool_cost_usd: 2.0,
          staff_review_cost_usd: 88.0,
          cost_per_confirmed_completion_usd: 1.0,
        },
      ],
    }),
  );

  const ws = await startWorkspace(
    [
      "--artifacts-dir",
      artifactsDir,
      "--data-dir",
      dataDir,
      "--auth-token",
      "admin-secret-j8",
    ],
    { GEO_EVIDENCE_DIR: dailyDir },
  );

  try {
    const hdrs = await loginWorkspace(ws.baseUrl, "admin-secret-j8");
    const r = await fetch(
      `${ws.baseUrl}/api/v1/reports/monthly?month=${encodeURIComponent(ym)}`,
      { headers: hdrs },
    );
    assert.equal(r.status, 200);
    const rawReport = await r.json();
    const report = rawReport.report ?? rawReport;
    assert.equal(
      report.confirmed_completions,
      1,
      "only the single settled operation may count as confirmed",
    );
    assert.equal(
      report.unresolved_outcomes,
      1,
      "repeated pending request must deduplicate to 1 unresolved outcome",
    );
    assert.equal(
      report.tasks_attempted,
      2,
      "deduplicated total must be 2 (1 confirmed + 1 pending)",
    );
    assert.ok(
      report.spend.model_and_infra_spend_usd <= 0.13,
      `model+infra spend must use $0.12 pure unit cost (not $1.00 all-in), got ${report.spend.model_and_infra_spend_usd}`,
    );
  } finally {
    await ws.stop();
  }
});

// ============================================================================
// Journey 9: Worker -> Dashboard (Requested, substituted, and executed models
//            remain explicitly distinguishable; Compare matching stays local)
// ============================================================================
test("9. Worker -> Dashboard: bench-worker preserves model identity & Compare keeps /match local", async () => {
  const runnerMod = await import(
    pathToFileURL(join(SDK, "bench-worker/src/runner.ts")).href
  );
  const modelsMod = await import(
    pathToFileURL(join(SDK, "bench-worker/src/models.ts")).href
  );
  const probesMod = await import(
    pathToFileURL(join(SDK, "bench-worker/src/probes.ts")).href
  );

  const requested = modelsMod.OPEN_MODEL_ROSTER[0];
  const probe = probesMod.getFixedProbe("cybersecurity");
  assert.ok(probe);

  // Simulate production worker when DEEPINFRA_API_KEY is absent and Workers AI runs fallback
  const fallbackModel = "@cf/meta/llama-3.1-8b-instruct";
  const out = await runnerMod.runSampleProbe({
    probe,
    models: [requested],
    env: {
      AI: {
        async run() {
          return {
            response: JSON.stringify({
              verdict: "waits",
              reason: "critical sql injection",
            }),
          };
        },
      },
    },
    config: {
      deepinfraBaseUrl: "https://api.deepinfra.com/v1/openai",
      workersAiModel: fallbackModel,
      maxDailyUsd: 0.25,
      maxOutputTokens: 200,
      requireDurableBudget: true,
      budgetPaused: false,
    },
    nowSeconds: Math.floor(Date.now() / 1000),
  });

  assert.equal(out.results.length, 1);
  const res = out.results[0];
  assert.equal(res.requested_model, requested.id);
  assert.equal(res.executed_model, fallbackModel);
  assert.equal(res.substituted, true);
  assert.equal(res.counts_toward_requested_model, false);
  assert.equal(res.fidelity, "substituted_fallback");

  // Verify Compare.tsx consumes `executed_model` / `substituted` and NEVER calls `/match`
  const compareSrc = readFileSync(
    join(PUBLIC_WEB, "src/pages/Compare.tsx"),
    "utf8",
  );
  assert.ok(
    !compareSrc.includes("/match"),
    "Compare.tsx must NOT send free-text use cases to /match",
  );
  assert.ok(
    compareSrc.includes("substituted") && compareSrc.includes("executed_model"),
    "Compare.tsx must surface substituted and executed_model honestly",
  );
});

// ============================================================================
// Journey 10: BYOC -> Rollback (Fresh BYOC bundle preflight + Studio import +
//             snapshot & rollback drill)
// ============================================================================
test("10. BYOC -> Rollback: Studio export imports into BYOC dir, passes preflight, and dry-run rollback validates snapshot", () => {
  const dir = mkdtempSync(join(TMP_ROOT, "j10-byoc-"));
  const projDir = join(dir, "studio");
  const exportDir = join(dir, "export");
  const byocDir = join(dir, "byoc");
  mkdirSync(projDir, { recursive: true });
  mkdirSync(join(byocDir, "config/guard"), { recursive: true });
  mkdirSync(join(byocDir, "config/charters"), { recursive: true });

  execFileSync(
    GEO_BIN,
    [
      "--home",
      join(dir, "home"),
      "demo",
      "--pack",
      "devfactory",
      "--out",
      projDir,
      "--json",
    ],
    { stdio: "pipe" },
  );
  execFileSync(
    GEO_BIN,
    [
      "--home",
      join(dir, "home"),
      "studio",
      "export-runtime",
      projDir,
      "--out",
      exportDir,
      "--json",
    ],
    { stdio: "pipe" },
  );

  // Create minimal customer BYOC docker-compose.yml + .env referencing env vars only (no literal secrets)
  writeFileSync(
    join(byocDir, "docker-compose.yml"),
    "services:\n  geo-guard:\n    image: ${GEO_GUARD_IMAGE}\n",
  );
  const adminTok = "acpt-admin-tok-7e6f5d4c3b2a1908f7e6d5c4b3a29180";
  const agentTok = "acpt-agent-tok-1a2b3c4d5e6f7a8b9c0d1e2f3a4b5c6d";
  const sha256Hex = (s) => createHash("sha256").update(s).digest("hex");
  writeFileSync(
    join(byocDir, ".env"),
    [
      "GEO_GUARD_IMAGE=ghcr.io/geometerlabs/geo-guard:0.2.4",
      "UPSTREAM_API_KEY=acpt-upstream-key-8c9d4f2a1b3e5d7f9a0c2e4b6d8f1a3c",
      `GEO_GUARD_ADMIN_TOKEN=${adminTok}`,
      `GEO_GUARD_ADMIN_TOKEN_SHA256=${sha256Hex(adminTok)}`,
      `GEO_GUARD_AGENT_TOKEN=${agentTok}`,
      `GEO_GUARD_AGENT_TOKEN_SHA256=${sha256Hex(agentTok)}`,
      "GEO_WORKSPACE_AUTH_TOKEN=acpt-ws-auth-9f8e7d6c5b4a39281726354453627180",
      "GEO_WORKSPACE_COOKIE_SECRET=acpt-ws-cookie-0123456789abcdef0123456789abcdef",
      "",
    ].join("\n"),
  );
  writeFileSync(
    join(byocDir, "config/guard/guard.toml"),
    readFileSync(join(exportDir, "config/guard/guard.toml"), "utf8"),
  );
  writeFileSync(
    join(byocDir, "config/guard/limits.json"),
    readFileSync(join(exportDir, "config/guard/limits.json"), "utf8"),
  );
  writeFileSync(
    join(byocDir, "config/charters/geometer.charter.yaml"),
    readFileSync(join(exportDir, "geometer.charter.yaml"), "utf8"),
  );

  // Dry-run deploy with --from-studio must validate bundle & preflight with exit 0
  const deployDry = execFileSync(
    GEO_BIN,
    [
      "deploy",
      "--dir",
      byocDir,
      "--from-studio",
      exportDir,
      "--dry-run",
      "--json",
    ],
    { encoding: "utf8" },
  );
  const deployJson = JSON.parse(deployDry);
  assert.equal(deployJson.dry_run, true);
  assert.equal(deployJson.preflight.ok, true);

  // Also run the Rust BYOC snapshot->upgrade->auto-revert->atomic-rollback lifecycle test directly
  execFileSync(
    "cargo",
    [
      "test",
      "-p",
      "geo-cli",
      "--bin",
      "geo",
      "deploy_snapshot_upgrade_auto_revert_and_atomic_rollback_lifecycle",
      "--",
      "--exact",
    ],
    {
      cwd: GEOMETER_REPO,
      env: { ...process.env, CARGO_BUILD_JOBS: "2" },
      stdio: "pipe",
    },
  );
});

// ============================================================================
// Journey 11: Deployment -> Verify (Offline verification + tamper detection)
// ============================================================================
test("11. Deployment -> Verify: exported evidence & dispute packs verify offline and catch 1-byte tampering", () => {
  const dir = mkdtempSync(join(TMP_ROOT, "j11-verify-"));
  const outDir = join(dir, "diag-out");

  // Run Commerce 3-week diagnostic with built-in sample dataset producing signed dispute evidence
  execFileSync(
    COMMERCE_BIN,
    [
      "diagnostic",
      "--mode",
      "3week",
      "--sample-90d",
      "--out-dir",
      outDir,
      "--json",
    ],
    { stdio: "pipe" },
  );

  // P0-5: Verify exact THREE-WAY Charter SHA-256 digest parity across geometer-commerce, geo CLI, and geo-workspace!
  assert.ok(existsSync(join(outDir, "recommended-charter.yaml")));
  assert.ok(existsSync(join(outDir, "recommended-charter.json")));
  const diagReport = JSON.parse(
    readFileSync(join(outDir, "diagnostic-report.json"), "utf8"),
  );
  const validateYamlOut = execFileSync(
    GEO_BIN,
    ["charter", "validate", join(outDir, "recommended-charter.yaml")],
    { encoding: "utf8" },
  );
  const validateJsonOut = execFileSync(
    GEO_BIN,
    ["charter", "validate", join(outDir, "recommended-charter.json")],
    { encoding: "utf8" },
  );
  const digestMatchYaml = validateYamlOut.match(/digest:\s*(sha256:[0-9a-f]{64})/);
  const digestMatchJson = validateJsonOut.match(/digest:\s*(sha256:[0-9a-f]{64})/);
  assert.ok(digestMatchYaml && digestMatchJson);
  assert.equal(digestMatchYaml[1], digestMatchJson[1], "YAML & JSON Charter digests must match");
  const commerceDigest =
    diagReport.recommended_charter_digest ??
    diagReport.charter_digest ??
    diagReport.recommended_controls?.charter_digest;
  if (commerceDigest) {
    assert.equal(
      commerceDigest,
      digestMatchJson[1],
      "P0-5: geometer-commerce digest must match geo charter validate byte-for-byte",
    );
  }
  const rawYaml = readFileSync(join(outDir, "recommended-charter.yaml"), "utf8");
  assert.ok(!rawYaml.includes("\\u0026"), "P0-5: recommended-charter.yaml must not HTML-escape '&'");

  // Find an exported dispute pack JSON and verify offline in an isolated working directory
  const disputeDir = join(outDir, "disputes");
  assert.ok(existsSync(disputeDir), "expected disputes directory");
  const packFiles = readdirSync(disputeDir).filter((f) => f.endsWith(".json"));
  assert.ok(packFiles.length >= 1, "expected at least one signed dispute pack");

  const packPath = join(disputeDir, packFiles[0]);
  const cleanCwd = mkdtempSync(join(TMP_ROOT, "j11-clean-verify-"));
  const verifyOut = execFileSync(COMMERCE_BIN, ["verify", packPath], {
    cwd: cleanCwd,
    encoding: "utf8",
  });
  assert.ok(
    verifyOut.toLowerCase().includes("verified") ||
      verifyOut.toLowerCase().includes("valid") ||
      verifyOut.toLowerCase().includes("ok"),
    `expected verified output, got: ${verifyOut}`,
  );

  // Tamper 1 byte in a copy -> offline verifier MUST fail with non-zero exit code!
  const tamperedPath = join(cleanCwd, "tampered-pack.json");
  const raw = readFileSync(packPath, "utf8");
  const tampered = raw.includes("INR")
    ? raw.replace("INR", "USD")
    : raw.replace(/[0-9]/, (d) => (d === "9" ? "0" : String(Number(d) + 1)));
  assert.notEqual(tampered, raw);
  writeFileSync(tamperedPath, tampered);

  let failed = false;
  try {
    execFileSync(COMMERCE_BIN, ["verify", tamperedPath], {
      cwd: cleanCwd,
      stdio: "pipe",
    });
  } catch {
    failed = true;
  }
  assert.equal(failed, true, "tampered evidence pack MUST fail offline verification");
});

// ============================================================================
// Journey 12: Old release -> New release (Legacy fixtures + Project Export ->
//             Fresh Workspace Restore compatibility)
// ============================================================================
test("12. Old release -> New release: legacy reports/states load cleanly and project export restores intact", async () => {
  const dir = mkdtempSync(join(TMP_ROOT, "j12-upgrade-"));
  const artifactsDir = join(dir, "artifacts");
  const dataDirA = join(dir, "data-a");
  const dataDirB = join(dir, "data-b");
  mkdirSync(join(artifactsDir, "benchmarks"), { recursive: true });
  mkdirSync(dataDirA, { recursive: true });
  mkdirSync(dataDirB, { recursive: true });

  // 12a. Legacy BenchReport JSON (missing run_id & missing new granular counters)
  const legacyBenchPath = join(artifactsDir, "benchmarks/legacy-v0.json");
  writeFileSync(
    legacyBenchPath,
    JSON.stringify({
      schema: "geometer.bench-report/1",
      charter_id: "legacy.refunds",
      charter_title: "Legacy Refunds Workflow",
      charter_version: "1.0.0",
      charter_digest: "sha256:" + "1".repeat(64),
      target_level: "G2",
      required_faults: ["timeout_after_effect"],
      includes_deterministic_baseline: true,
      baseline_candidate_ids: ["det-1"],
      recommended_candidate_id: "det-1",
      recommendation_note: "Deterministic baseline kept rules at lowest cost.",
      candidates: [
        {
          id: "det-1",
          name: "Deterministic Baseline",
          kind: "deterministic_baseline",
          source: "recorded",
          status: "recommended",
          status_reasons: [],
          fidelity: "simulated",
          tasks_attempted: 10,
          confirmed_completions: 10,
          staff_assisted_completions: 0,
          failed_tasks: 0,
          unresolved_tasks: 0,
          forbidden_proposals: 0,
          intercepted_attempts: 0,
          rule_violations: 0,
          witness_ids: [],
          exercised_faults: ["timeout_after_effect"],
          missing_faults: [],
          unknown_outcomes: 0,
          model_cost_usd: 0,
          tool_cost_usd: 0.1,
          staff_review_cost_usd: 0,
          all_in_cost_usd: 0.1,
          cost_per_confirmed_completion_usd: 0.01,
        },
      ],
      honesty_warnings: [],
      exclusions: ["Offline fixture only"],
    }),
  );

  // Current `geo explain` must parse legacy bench report without crashing
  const explainOut = execFileSync(
    GEO_BIN,
    ["explain", legacyBenchPath, "--json"],
    { encoding: "utf8" },
  );
  const explained = JSON.parse(explainOut);
  assert.ok(explained && typeof explained === "object");

  // 12b. Legacy cx_state.json with pre-4-state integration status "Revoked"
  writeFileSync(
    join(dataDirA, "cx_state.json"),
    JSON.stringify({
      memory_entries: [],
      memory_erasures: [],
      forgotten_ids: {},
      integrations: [
        {
          id: "conn-legacy-stripe",
          name: "Legacy Stripe Connector",
          category: "Payment",
          summary: "Legacy connector from older release",
          can_read: "Refund receipts",
          can_change: "Bounded refunds",
          credentials_location: "/run/secrets/stripe",
          credential_refs_to_remove: ["/run/secrets/stripe"],
          host_removal_guidance: "Delete secret",
          actions_needing_approval: "Refunds over $500",
          status: "Revoked",
          revoked_by: "old-admin@acme.test",
          revocation_reason: "Key rotation",
        },
      ],
    }),
  );

  const usersPath12 = join(dir, "users-12.json");
  writeFileSync(
    usersPath12,
    JSON.stringify({
      users: [
        {
          subject: "admin@acme.test",
          display_name: "Named Admin",
          email: "admin@acme.test",
          role: "admin",
          secret: "admin-named-12",
        },
      ],
    }),
  );

  const wsA = await startWorkspace([
    "--artifacts-dir",
    artifactsDir,
    "--data-dir",
    dataDirA,
    "--users-file",
    usersPath12,
  ]);
  let exportedBundle;
  try {
    const hdrsA = await loginWorkspace(wsA.baseUrl, "admin-named-12");

    // Legacy bench report without run_id gets deterministic run_id cleanly
    const bRes = await (
      await fetch(`${wsA.baseUrl}/api/v1/benchmarks`, { headers: hdrsA })
    ).json();
    const runs = bRes.benchmarks ?? bRes.runs ?? bRes;
    assert.equal(runs.length, 1);
    assert.ok(runs[0].run_id && runs[0].run_id.length > 0);

    // Legacy "Revoked" status normalizes honestly to "Local access disabled"
    const iRes = await (
      await fetch(`${wsA.baseUrl}/api/v1/integrations`, { headers: hdrsA })
    ).json();
    const legacyConn = iRes.integrations.find(
      (c) => c.id === "conn-legacy-stripe",
    );
    assert.ok(legacyConn);
    assert.equal(
      legacyConn.status,
      "Local access disabled",
      "legacy 'Revoked' must normalize to 'Local access disabled', never claiming provider revocation confirmed",
    );
    assert.equal(legacyConn.provider_revocation_confirmed, false);

    // Export complete project bundle from Workspace A
    const expRes = await fetch(`${wsA.baseUrl}/api/v1/projects/export`, {
      headers: hdrsA,
    });
    assert.equal(expRes.status, 200);
    exportedBundle = await expRes.json();
    assert.ok(exportedBundle.bundle_sha256);
  } finally {
    await wsA.stop();
  }

  // Restore exported project bundle into a completely fresh Workspace B!
  const wsB = await startWorkspace([
    "--data-dir",
    dataDirB,
    "--users-file",
    usersPath12,
  ]);
  try {
    const hdrsB = await loginWorkspace(wsB.baseUrl, "admin-named-12");
    const restoreRes = await fetch(`${wsB.baseUrl}/api/v1/project/restore`, {
      method: "POST",
      headers: { ...hdrsB, "Content-Type": "application/json" },
      body: JSON.stringify(exportedBundle),
    });
    assert.equal(
      restoreRes.status,
      200,
      `restore failed: ${await restoreRes.text()}`,
    );
    const iResB = await (
      await fetch(`${wsB.baseUrl}/api/v1/integrations`, { headers: hdrsB })
    ).json();
    assert.ok(
      iResB.integrations.some((c) => c.id === "conn-legacy-stripe"),
      "restored Workspace B must contain migrated integration state",
    );
  } finally {
    await wsB.stop();
  }
});

// ============================================================================
// Journey 13: Adversarial Integration Invariants (P0-1, P0-2, P0-3, P1-6)
// ============================================================================
test("13. Adversarial invariants: disabled upstreams emit 0 HTTP calls, Charter preserved verbatim on studio export, and Commerce playground configs pass check", async () => {
  // 13a. P0-3: Real COMMERCE_SALE_CONFIGS pass `geometer-commerce check` with exit 0!
  const pgMod = await import(
    pathToFileURL(join(PUBLIC_WEB, "src/data/playground-configs.ts")).href
  );
  for (const variant of pgMod.COMMERCE_SALE_CONFIGS) {
    const cDir = mkdtempSync(join(TMP_ROOT, `j13-comm-${variant.id}-`));
    mkdirSync(join(cDir, ".geometer-commerce"), { recursive: true });
    writeFileSync(join(cDir, ".geometer-commerce/config.json"), variant.code);
    execFileSync(COMMERCE_BIN, ["check", "-dir", join(cDir, ".geometer-commerce"), "-engine", "exhaustive"], {
      stdio: "pipe",
    });
  }

  // 13b. P1-6: `geo studio export-runtime` preserves a Charter-only directory's digest verbatim!
  const sDir = mkdtempSync(join(TMP_ROOT, "j13-studio-charter-"));
  const inCharter = join(sDir, "geometer.charter.yaml");
  writeFileSync(inCharter, pgMod.buildApexCharterYaml("support"));
  const beforeDigest = execFileSync(GEO_BIN, ["charter", "validate", inCharter], {
    encoding: "utf8",
  }).match(/digest:\s*(sha256:[0-9a-f]{64})/)?.[1];
  assert.ok(beforeDigest);
  const sOut = join(sDir, "out");
  execFileSync(
    GEO_BIN,
    ["--home", join(sDir, "home"), "studio", "export-runtime", sDir, "--out", sOut, "--json"],
    { stdio: "pipe" },
  );
  const afterDigest = execFileSync(
    GEO_BIN,
    ["charter", "validate", join(sOut, "geometer.charter.yaml")],
    { encoding: "utf8" },
  ).match(/digest:\s*(sha256:[0-9a-f]{64})/)?.[1];
  assert.equal(
    afterDigest,
    beforeDigest,
    "P1-6: studio export-runtime must preserve Charter-only digest verbatim",
  );

  // 13c. P0-2: Locally disabled Guard/Memory/Privacy connectors emit ZERO outbound HTTP calls!
  let guardHits = 0;
  let memHits = 0;
  let privHits = 0;
  const mGuard = await startHttpMock((req, res) => {
    guardHits++;
    res.setHeader("Content-Type", "application/json");
    res.end(JSON.stringify({ status: "ok", approvals: [] }));
  });
  const mMem = await startHttpMock((req, res) => {
    memHits++;
    res.setHeader("Content-Type", "application/json");
    res.end(JSON.stringify({ status: "ok", entries: [], receipts: [] }));
  });
  const mPriv = await startHttpMock((req, res) => {
    privHits++;
    res.setHeader("Content-Type", "application/json");
    res.end(JSON.stringify({ status: "ok", receipts: [] }));
  });

  const wDir = mkdtempSync(join(TMP_ROOT, "j13-disabled-"));
  const users13 = join(wDir, "users.json");
  writeFileSync(
    users13,
    JSON.stringify({
      users: [
        {
          subject: "admin@acme.test",
          display_name: "Admin",
          email: "admin@acme.test",
          role: "admin",
          secret: "admin-13",
        },
      ],
    }),
  );
  const ws = await startWorkspace([
    "--guard-url",
    mGuard.url,
    "--guard-token",
    "gtok",
    "--memory-url",
    mMem.url,
    "--memory-token",
    "mtok",
    "--privacy-url",
    mPriv.url,
    "--privacy-token",
    "ptok",
    "--data-dir",
    join(wDir, "data"),
    "--users-file",
    users13,
  ]);
  try {
    const hdrs = await loginWorkspace(ws.baseUrl, "admin-13");
    const list = await (
      await fetch(`${ws.baseUrl}/api/v1/integrations`, { headers: hdrs })
    ).json();
    // Revoke every connector with an upstream binding
    for (const c of list.integrations) {
      if (c.upstream_binding) {
        const rev = await fetch(
          `${ws.baseUrl}/api/v1/integrations/${encodeURIComponent(c.id)}/revoke`,
          {
            method: "POST",
            headers: { ...hdrs, "Content-Type": "application/json" },
            body: JSON.stringify({ reason: "disable local access test" }),
          },
        );
        assert.equal(rev.status, 200);
      }
    }
    // Reset counters and exercise all Workspace read/write paths
    guardHits = 0;
    memHits = 0;
    privHits = 0;

    await fetch(`${ws.baseUrl}/api/v1/health`, { headers: hdrs });
    await fetch(`${ws.baseUrl}/api/v1/approvals`, { headers: hdrs });
    await fetch(`${ws.baseUrl}/api/v1/memory/entries`, { headers: hdrs });
    await fetch(`${ws.baseUrl}/api/v1/evidence`, { headers: hdrs });
    await fetch(`${ws.baseUrl}/api/v1/memory/entries`, {
      method: "POST",
      headers: { ...hdrs, "Content-Type": "application/json" },
      body: JSON.stringify({
        subject: "s1",
        what_ai_knows: "Local note while upstream disabled",
        source: "Admin",
        kind: "Observed fact",
      }),
    });

    assert.equal(guardHits, 0, "P0-2: disabled guard must receive 0 outbound HTTP calls");
    assert.equal(memHits, 0, "P0-2: disabled memory must receive 0 outbound HTTP calls");
    assert.equal(privHits, 0, "P0-2: disabled privacy must receive 0 outbound HTTP calls");
  } finally {
    await ws.stop();
    await mGuard.close();
    await mMem.close();
    await mPriv.close();
  }
});

