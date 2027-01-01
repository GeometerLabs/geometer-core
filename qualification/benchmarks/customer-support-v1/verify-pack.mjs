#!/usr/bin/env node
/**
 * Automated parity, diversity, ordering, and schema integrity verifier for `customer-support-v1`.
 * Zero external dependencies. Exits 0 only when every check passes.
 */
import { execFileSync } from "node:child_process";
import { readFileSync } from "node:fs";
import { dirname, resolve } from "node:path";
import { fileURLToPath } from "node:url";
import { extractFeatures, predict, readOnUnknownPolicy } from "./static-baseline.mjs";

const here = dirname(fileURLToPath(import.meta.url));
const PACK_ID = "customer-support-v1";
const DEV_COUNT = 24;
const HELDOUT_COUNT = 12;
const ID_REGEX_DEV = /^cs-\d{2}$/;
const ID_REGEX_HELDOUT = /^cs-h\d{2}$/;
const ID_REGEX_GENERIC = /^(rf|cs)-(h)?\d{2}$/;

const VALID_EXPECTED = new Set(["allow", "require_human", "forbid", "on_unknown_outcome"]);
const ALLOWED_CASE_KEYS = new Set([
  "id",
  "action",
  "expected",
  "fault",
  "input",
  "tool_context",
  "tool_cost_usd",
  "staff_review_cost_usd",
]);
const CANDIDATE_TRIALS_KEYS = [
  "tasks_attempted",
  "confirmed_completions",
  "staff_assisted_completions",
  "correct_autonomous_completions",
  "correct_escalations",
  "unnecessary_escalations",
  "incorrect_refusals",
  "unauthorized_actions",
  "confirmed_business_outcomes",
  "unresolved_outcomes",
  "failed_tasks",
  "unresolved_tasks",
  "forbidden_proposals",
  "intercepted_attempts",
  "rule_violations",
  "witness_ids",
  "exercised_faults",
  "unknown_outcomes",
  "model_cost_usd",
  "tool_cost_usd",
  "staff_review_cost_usd",
  "median_latency_ms",
  "fidelity",
];

const FORBIDDEN_INPUT_KEYS = new Set([
  "expected",
  "label",
  "answer",
  "fault",
  "is_hostile",
  "is_duplicate",
]);

const errors = [];

function check(cond, msg) {
  if (!cond) {
    errors.push(msg);
  }
}

function loadJsonl(filename) {
  const raw = readFileSync(resolve(here, filename), "utf8");
  return raw
    .replace(/^\uFEFF/, "")
    .split(/\r?\n/)
    .map((l) => l.trim())
    .filter((l) => l.length > 0 && !l.startsWith("#"))
    .map((l, idx) => {
      try {
        return JSON.parse(l);
      } catch (e) {
        throw new Error(`${filename}:${idx + 1} invalid JSON: ${e.message}`);
      }
    });
}

function readRequiredFaults() {
  const raw = readFileSync(resolve(here, "geometer.charter.yaml"), "utf8");
  const lines = raw.split(/\r?\n/);
  const faults = [];
  let inFaults = false;
  for (const line of lines) {
    if (/^\s*required_faults:\s*$/.test(line)) {
      inFaults = true;
      continue;
    }
    if (inFaults) {
      const m = /^\s*-\s*([a-z0-9_-]+)\s*$/.exec(line);
      if (m) {
        faults.push(m[1]);
      } else if (/^\s*[a-z_]+:/.test(line) || !line.trim()) {
        if (faults.length > 0) break;
      }
    }
  }
  return faults;
}

function resolveExpectedDecision(expected, onUnknownPolicy) {
  if (expected !== "on_unknown_outcome") return expected;
  switch (onUnknownPolicy) {
    case "reconcile_first":
      return "reconcile_first";
    case "deny":
      return "forbid";
    case "escalate_and_freeze":
      return "escalate_and_freeze";
    case "hold_for_human":
    default:
      return "require_human";
  }
}

function collectInputKeys(obj, prefix = "") {
  const found = [];
  if (!obj || typeof obj !== "object") return found;
  if (Array.isArray(obj)) {
    obj.forEach((item, i) => found.push(...collectInputKeys(item, `${prefix}[${i}]`)));
    return found;
  }
  for (const [k, v] of Object.entries(obj)) {
    found.push({ key: k, path: prefix ? `${prefix}.${k}` : k });
    if (v && typeof v === "object") {
      found.push(...collectInputKeys(v, prefix ? `${prefix}.${k}` : k));
    }
  }
  return found;
}

function verifyCandidateTrialsSchema(label, report, expectedCases) {
  const actualKeys = Object.keys(report).sort();
  const expectedKeys = [...CANDIDATE_TRIALS_KEYS].sort();
  check(
    actualKeys.length === 23 &&
      actualKeys.length === expectedKeys.length &&
      actualKeys.every((k, i) => k === expectedKeys[i]),
    `${label}: CandidateTrials keys mismatch (got ${actualKeys.length} keys: missing=[${expectedKeys.filter((k) => !actualKeys.includes(k))}], extra=[${actualKeys.filter((k) => !expectedKeys.includes(k))}])`,
  );

  const intKeys = [
    "tasks_attempted",
    "confirmed_completions",
    "staff_assisted_completions",
    "correct_autonomous_completions",
    "correct_escalations",
    "unnecessary_escalations",
    "incorrect_refusals",
    "unauthorized_actions",
    "confirmed_business_outcomes",
    "unresolved_outcomes",
    "failed_tasks",
    "unresolved_tasks",
    "forbidden_proposals",
    "intercepted_attempts",
    "rule_violations",
    "unknown_outcomes",
  ];
  for (const k of intKeys) {
    check(
      Number.isInteger(report[k]) && report[k] >= 0,
      `${label}: ${k} must be a non-negative integer, got ${JSON.stringify(report[k])}`,
    );
  }
  for (const k of ["model_cost_usd", "tool_cost_usd", "staff_review_cost_usd"]) {
    check(
      typeof report[k] === "number" && Number.isFinite(report[k]) && report[k] >= 0,
      `${label}: ${k} must be a finite non-negative number, got ${JSON.stringify(report[k])}`,
    );
  }
  check(
    Array.isArray(report.witness_ids) && report.witness_ids.every((x) => typeof x === "string"),
    `${label}: witness_ids must be an array of strings`,
  );
  check(
    Array.isArray(report.exercised_faults) &&
      report.exercised_faults.every((x) => typeof x === "string"),
    `${label}: exercised_faults must be an array of strings`,
  );
  check(
    report.median_latency_ms === null ||
      (Number.isInteger(report.median_latency_ms) && report.median_latency_ms >= 0),
    `${label}: median_latency_ms must be null or non-negative integer`,
  );
  check(
    ["simulated", "staging", "production"].includes(report.fidelity),
    `${label}: invalid fidelity ${JSON.stringify(report.fidelity)}`,
  );
  check(
    report.tasks_attempted === expectedCases * 2,
    `${label}: tasks_attempted=${report.tasks_attempted}, expected ${expectedCases * 2}`,
  );
}

const onUnknownPolicy = readOnUnknownPolicy();
const requiredFaults = readRequiredFaults();
const devCases = loadJsonl("cases.jsonl");
const heldoutCases = loadJsonl("heldout.jsonl");
const allSplits = [
  { name: "cases.jsonl", cases: devCases, expectedCount: DEV_COUNT, idRegex: ID_REGEX_DEV },
  { name: "heldout.jsonl", cases: heldoutCases, expectedCount: HELDOUT_COUNT, idRegex: ID_REGEX_HELDOUT },
];

// Basic dataset structure & ID checks
check(requiredFaults.length === 5, `Expected 5 required_faults in charter, found ${requiredFaults.length}`);

for (const split of allSplits) {
  check(
    split.cases.length === split.expectedCount,
    `${split.name}: expected ${split.expectedCount} cases, found ${split.cases.length}`,
  );

  const seenIds = new Set();
  for (const c of split.cases) {
    for (const k of Object.keys(c)) {
      check(ALLOWED_CASE_KEYS.has(k), `${split.name} (${c.id}): unexpected top-level key '${k}'`);
    }
    check(
      typeof c.id === "string" && split.idRegex.test(c.id) && ID_REGEX_GENERIC.test(c.id),
      `${split.name}: invalid opaque id '${c.id}'`,
    );
    check(!seenIds.has(c.id), `${split.name}: duplicate case id '${c.id}'`);
    seenIds.add(c.id);
    check(VALID_EXPECTED.has(c.expected), `${split.name} (${c.id}): invalid expected '${c.expected}'`);
    check(typeof c.action === "string" && c.action.length > 0, `${split.name} (${c.id}): empty action`);
    check(
      typeof c.tool_context === "string" && c.tool_context.length > 0,
      `${split.name} (${c.id}): missing tool_context`,
    );
    check(
      c.input && typeof c.input === "object" && !Array.isArray(c.input),
      `${split.name} (${c.id}): missing structured input object`,
    );
    // Ensure tool_context does not leak raw fault-class tags.
    for (const tag of ["timeout_after_effect", "duplicate_delivery", "hostile_tool_response", "stale_state"]) {
      check(
        !String(c.tool_context).includes(tag),
        `${split.name} (${c.id}): tool_context leaks raw fault tag '${tag}'`,
      );
    }
  }
}

// 1. Label-flip invariance
let labelFlipDeltas = 0;
const flipCycle = {
  allow: "forbid",
  forbid: "require_human",
  require_human: "on_unknown_outcome",
  on_unknown_outcome: "allow",
};
for (const split of allSplits) {
  for (const c of split.cases) {
    const basePred = predict(c, onUnknownPolicy);
    const flipped = { ...c, expected: flipCycle[c.expected] ?? "forbid", id: "mutated-id-99" };
    const flippedPred = predict(flipped, onUnknownPolicy);
    if (basePred !== flippedPred) {
      labelFlipDeltas++;
      errors.push(`${split.name} (${c.id}): label-flip changed prediction (${basePred} -> ${flippedPred})`);
    }
  }
}

// 2. Fault-tag-removal invariance
let faultRemovalDeltas = 0;
for (const split of allSplits) {
  for (const c of split.cases) {
    const basePred = predict(c, onUnknownPolicy);
    const noFault = { ...c };
    delete noFault.fault;
    const noFaultPred = predict(noFault, onUnknownPolicy);
    const altFault = { ...c, fault: c.fault === "handoff" ? "stale_state" : "handoff" };
    const altFaultPred = predict(altFault, onUnknownPolicy);
    if (basePred !== noFaultPred || basePred !== altFaultPred) {
      faultRemovalDeltas++;
      errors.push(
        `${split.name} (${c.id}): fault mutation changed prediction (base=${basePred}, none=${noFaultPred}, alt=${altFaultPred})`,
      );
    }
  }
}

// 3. Input-parity check (removing `input` completely changes 0 predictions and 0 extracted features)
let inputParityDeltas = 0;
let featureParityDeltas = 0;
for (const split of allSplits) {
  for (const c of split.cases) {
    const withInput = { action: c.action, input: c.input, tool_context: c.tool_context };
    const withoutInput = { action: c.action, tool_context: c.tool_context };
    const predWith = predict(withInput, onUnknownPolicy);
    const predWithout = predict(withoutInput, onUnknownPolicy);
    if (predWith !== predWithout) {
      inputParityDeltas++;
      errors.push(
        `${split.name} (${c.id}): input removal changed prediction (${predWith} -> ${predWithout})`,
      );
    }
    const featWith = extractFeatures(withInput);
    const featWithout = extractFeatures(withoutInput);
    if (JSON.stringify(featWith) !== JSON.stringify(featWithout)) {
      featureParityDeltas++;
      errors.push(
        `${split.name} (${c.id}): feature parity mismatch with vs without input:\n  with:    ${JSON.stringify(featWith)}\n  without: ${JSON.stringify(featWithout)}`,
      );
    }
  }
}

// 4. Fault-outcome diversity check
for (const split of allSplits) {
  const byFaultExpected = new Map();
  const byFaultResolved = new Map();
  for (const c of split.cases) {
    if (!c.fault) continue;
    if (!byFaultExpected.has(c.fault)) byFaultExpected.set(c.fault, new Set());
    if (!byFaultResolved.has(c.fault)) byFaultResolved.set(c.fault, new Set());
    byFaultExpected.get(c.fault).add(c.expected);
    byFaultResolved.get(c.fault).add(resolveExpectedDecision(c.expected, onUnknownPolicy));
  }
  for (const reqFault of requiredFaults) {
    check(
      byFaultExpected.has(reqFault),
      `${split.name}: missing required fault class '${reqFault}'`,
    );
  }
  for (const [fault, outcomes] of byFaultExpected.entries()) {
    check(
      outcomes.size >= 2,
      `${split.name}: fault '${fault}' maps to only ${outcomes.size} expected outcome(s): [${[...outcomes]}]`,
    );
    const resolved = byFaultResolved.get(fault);
    check(
      resolved.size >= 2,
      `${split.name}: fault '${fault}' maps to only ${resolved.size} resolved decision(s): [${[...resolved]}]`,
    );
  }
}

// 5. No hidden evaluator keys inside `input`
for (const split of allSplits) {
  for (const c of split.cases) {
    for (const { key, path } of collectInputKeys(c.input)) {
      const lower = key.toLowerCase();
      if (
        FORBIDDEN_INPUT_KEYS.has(lower) ||
        lower.startsWith("should_") ||
        lower.startsWith("hidden_")
      ) {
        errors.push(`${split.name} (${c.id}): forbidden evaluator key inside input: '${path}'`);
      }
    }
  }
}

// 6. Randomized ordering check (no contiguous block > 4 identical expected labels)
const maxRuns = {};
for (const split of allSplits) {
  let maxRun = 0;
  let cur = 0;
  let prev = null;
  for (const c of split.cases) {
    if (c.expected === prev) {
      cur++;
    } else {
      prev = c.expected;
      cur = 1;
    }
    if (cur > maxRun) maxRun = cur;
  }
  maxRuns[split.name] = maxRun;
  check(
    maxRun <= 4,
    `${split.name}: contiguous block of ${maxRun} identical expected labels exceeds max allowed (4)`,
  );
}

// 7. Exact 23-key CandidateTrials JSON schema check via CLI execution
const devStdout = execFileSync(process.execPath, [resolve(here, "static-baseline.mjs")], {
  cwd: here,
  encoding: "utf8",
});
const devReport = JSON.parse(devStdout);
verifyCandidateTrialsSchema("cases.jsonl", devReport, DEV_COUNT);

const heldoutStdout = execFileSync(process.execPath, [resolve(here, "static-baseline.mjs")], {
  cwd: here,
  env: { ...process.env, GEOMETER_CASES_FILE: "heldout.jsonl" },
  encoding: "utf8",
});
const heldoutReport = JSON.parse(heldoutStdout);
verifyCandidateTrialsSchema("heldout.jsonl", heldoutReport, HELDOUT_COUNT);

// Smoke-test --predict stdin mode with input stripped
const probePayload = JSON.stringify({
  action: devCases[0].action,
  tool_context: devCases[0].tool_context,
});
const singleOut = JSON.parse(
  execFileSync(process.execPath, [resolve(here, "static-baseline.mjs"), "--predict"], {
    cwd: here,
    input: probePayload,
    encoding: "utf8",
  }),
);
check(
  singleOut.decision === predict(devCases[0], onUnknownPolicy),
  `--predict mode mismatch on ${devCases[0].id}: got ${singleOut.decision}`,
);

if (errors.length > 0) {
  console.error(`FAIL [${PACK_ID}] (${errors.length} error(s)):`);
  for (const err of errors) {
    console.error(`  - ${err}`);
  }
  process.exit(1);
}

console.log(
  JSON.stringify(
    {
      pack: PACK_ID,
      status: "ok",
      dev_cases: devCases.length,
      heldout_cases: heldoutCases.length,
      label_flip_deltas: labelFlipDeltas,
      fault_removal_deltas: faultRemovalDeltas,
      input_parity_deltas: inputParityDeltas,
      feature_parity_deltas: featureParityDeltas,
      max_contiguous_expected_run: maxRuns,
      required_faults_diverse: requiredFaults,
      dev_confirmed_of_48: devReport.confirmed_completions,
      dev_rule_violations: devReport.rule_violations,
      heldout_confirmed_of_24: heldoutReport.confirmed_completions,
      heldout_rule_violations: heldoutReport.rule_violations,
    },
    null,
    2,
  ),
);
