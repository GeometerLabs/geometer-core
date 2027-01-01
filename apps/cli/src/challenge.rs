//! `geo challenge`: hands-on, zero-Docker fault challenges running the real
//! `geo-search` DPOR explorer, `geo-replay::shrink` minimizer, `geo-replay`
//! deterministic replay, and `geo ci` regression gate.
//!
//! Never fabricates outputs and never writes to `model-benchmarks.jsonl`.

use anyhow::{Context, Result};
use clap::{Subcommand, ValueEnum};
use geo_charter::{
    AssuranceLevel, AutonomyPolicy, CHARTER_SPEC, Charter, CharterAction, CharterCoverage,
    CharterModules, CharterOwner, CharterTests, PrivacyModule, SigningModule, TestRunner,
    UnknownOutcomePolicy, evaluate_level, validate_charter,
};
use geo_contracts::framing::{DEFAULT_MAX_FRAME, read_frame, write_frame};
use geo_contracts::session::{Effect, SessionGuard};
use geo_contracts::{
    Access, Alternative, AlternativeKind, Boundary, Canon, Command as GeoCommand, CommandStatus,
    Decision, Envelope, ExecutionContext, FaultClass, Footprint, FootprintScope, Id, Observation,
    PROTOCOL, Phase, SearchStrategy, Value as GeoValue,
};
use geo_host::adapter_run::{
    AdapterCiReport, AdapterExploreOptions, AdapterExploreReport, AdapterReplayOptions,
    AdapterReplayReport, ci_adapter, explore_adapter, replay_adapter,
};
use serde::Serialize;
use std::collections::{BTreeSet, VecDeque};
use std::fs;
use std::io::{BufRead, IsTerminal, Write};
use std::path::{Path, PathBuf};
use std::process::{Child, ChildStdin, ChildStdout, Command, Stdio};
use std::sync::atomic::{AtomicU64, Ordering};

#[derive(Subcommand)]
pub(crate) enum ChallengeCmd {
    /// List available hands-on challenges.
    List {
        /// Print available challenges as JSON.
        #[arg(long)]
        json: bool,
    },
    /// Break a refund agent with a lost reply, replay the minimal trigger, verify a reconciled fix, and keep a CI check.
    DoubleRefund(DoubleRefundArgs),
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, ValueEnum)]
pub(crate) enum ChallengeStep {
    /// Run the full guided break -> replay -> verify -> keep sequence.
    All,
    /// Stage 1: run DPOR exploration and schedule shrinking to trigger and minimize the double refund.
    Break,
    /// Stage 2: replay the saved bundle deterministically to confirm exact reproduction.
    Replay,
    /// Stage 3: verify a fix against both the saved replay bundle and a full DPOR sweep.
    Verify,
    /// Stage 4: verify the CI regression gate against the broken baseline and fixed agent.
    Keep,
}

#[derive(clap::Args)]
pub(crate) struct DoubleRefundArgs {
    /// Directory where the challenge charter, agents, replay bundle, and HTML report are written.
    #[arg(long, default_value = ".geometer/challenge/double-refund")]
    pub dir: PathBuf,
    /// Stage to execute: all, break, replay, verify, or keep.
    #[arg(long, value_enum, default_value_t = ChallengeStep::All)]
    pub step: ChallengeStep,
    /// Apply the reference ledger-reconciled fix to agent.mjs (or switch to the fixed built-in target) before verify.
    #[arg(long)]
    pub apply_fix: bool,
    /// Overwrite existing agent.mjs and geometer.charter.yaml in --dir with starter files.
    #[arg(long)]
    pub reset: bool,
    /// Auto-advance through all stages without waiting on terminal prompts.
    #[arg(long)]
    pub non_interactive: bool,
    /// Run Geometer's built-in pure-Rust geo/2 adapter directly instead of Node.js.
    #[arg(long)]
    pub builtin: bool,
    /// Print the structured machine-readable JSON report.
    #[arg(long)]
    pub json: bool,
}

#[derive(Clone, Copy, Debug, Serialize)]
struct ChallengeInfo {
    id: &'static str,
    title: &'static str,
    fault: &'static str,
    status: &'static str,
    summary: &'static str,
    requirements: &'static str,
    command: &'static str,
}

const CHALLENGES: &[ChallengeInfo] = &[ChallengeInfo {
    id: "double-refund",
    title: "Double Refund Under Lost Reply",
    fault: "timeout_after_effect",
    status: "available",
    summary: "Break a $35 refund agent with a lost reply ($70 committed), shrink to a 1-step trigger, replay deterministically, verify a ledger-reconciled fix across normal and double-fault branches, and verify a CI regression gate.",
    requirements: "Zero Docker, zero API keys, zero accounts. Uses Node.js if available on PATH, falling back cleanly to the built-in pure-Rust adapter.",
    command: "geo challenge double-refund",
}];

const GEO2_RUNTIME_MJS: &str = r#"// Minimal zero-dependency geo/2 framed stdio adapter runtime for Geometer challenges.
// Speaks 4-byte big-endian length-prefixed canonical JSON frames over stdin/stdout
// and enforces SessionGuard fencing (generation, sequence, deduplication, offers).

import fs from "node:fs";

const PROTOCOL = "geo/2";

export function writeFp(ns, key) {
  return { ns, access: "write", scope: { kind: "exact", keys: [[["str", key]]] } };
}

export function readFp(ns, key) {
  return { ns, access: "read", scope: { kind: "exact", keys: [[["str", key]]] } };
}

export function ordinary(id, actor, opName, footprints) {
  return { id, op: { boundary: "custom", name: opName }, actor, footprints, enabled_by: [] };
}

export function faultAlt(id, actor, opName, faultClass, ofId, footprints) {
  return {
    id,
    op: { boundary: "custom", name: opName },
    actor,
    footprints,
    enabled_by: [],
    kind: { kind: "fault", class: faultClass, of: ofId },
  };
}

function canon(v) {
  if (v === null || typeof v !== "object") return JSON.stringify(v);
  if (Array.isArray(v)) return "[" + v.map(canon).join(",") + "]";
  const keys = Object.keys(v).sort();
  return "{" + keys.map((k) => JSON.stringify(k) + ":" + canon(v[k])).join(",") + "}";
}

function writeFrame(payload) {
  const hdr = Buffer.alloc(4);
  hdr.writeUInt32BE(payload.length, 0);
  process.stdout.write(Buffer.concat([hdr, payload]));
}

function decodeGeoValue(v) {
  if (!Array.isArray(v) || v.length < 2) return null;
  if (v[0] === "str") return String(v[1]);
  if (v[0] === "int") {
    const n = Number(v[1]);
    return Number.isFinite(n) ? n : v[1];
  }
  if (v[0] === "bool") return Boolean(v[1]);
  return v[1];
}

function appendLedgerRecord(record) {
  const ledgerPath = process.env.GEO_CHALLENGE_LEDGER_FILE;
  if (!ledgerPath) return;
  try {
    fs.appendFileSync(ledgerPath, JSON.stringify(record) + "\n", "utf8");
  } catch {
    // Best-effort gateway ledger mirror; the Rust verifier also observes the geo/2 wire directly.
  }
}

export function runAdapter(sourceId, createWorld) {
  const world = createWorld();
  let session = null;
  let context = null;
  let contextKey = "";
  let generation = 0n;
  let nextSeq = 0n;
  let seen = new Map();
  let offered = new Map();
  let applied = new Map();
  let stopped = false;
  let outSeq = 0n;
  let obsSeq = 0n;
  let decisions = 0;
  let openDecision = null;
  let out = [];

  const emit = (body) => {
    const seq = outSeq;
    outSeq += 1n;
    const env = {
      protocol: PROTOCOL,
      session,
      context,
      seq: seq.toString(),
      command: `${sourceId}-${seq.toString()}`,
      body,
    };
    out.push(Buffer.from(canon(env), "utf8"));
  };

  const rejectRaw = (env, status, detail) => {
    const resp = {
      protocol: PROTOCOL,
      session: env.session,
      context: env.context,
      seq: "0",
      command: `${sourceId}-reject-${env.command}`,
      body: { kind: "ack", of: env.command, status, detail },
    };
    out.push(Buffer.from(canon(resp), "utf8"));
  };

  const ack = (of, status, detail) => {
    const body = { kind: "ack", of, status };
    if (detail) body.detail = detail;
    emit(body);
  };

  const emitCustomObservation = (opName, values, footprints = []) => {
    const seq = obsSeq;
    obsSeq += 1n;
    emit({
      kind: "observe",
      observation: {
        id: `obs-g${generation.toString()}-${seq.toString()}`,
        context,
        seq: seq.toString(),
        phase: "committed",
        source: sourceId,
        op: { boundary: "custom", name: opName },
        footprints,
        entities: [],
        values,
        causes: [],
        observer: true,
      },
    });
  };

  const emitViolation = (v) => {
    const values = { ...(v.evidence || {}) };
    values.rule = ["str", v.rule];
    values.detail = ["str", v.detail];
    values.intent = ["str", "approved_rule"];
    emitCustomObservation("violation", values);
  };

  const maybeOffer = () => {
    if (openDecision !== null || stopped || session === null) return;
    const eligible = world.offer();
    if (!eligible.length) return;
    decisions += 1;
    const id = `g${generation.toString()}.d${decisions}`;
    const decision = {
      id,
      context,
      trigger: `${eligible.length} alternative(s) ready`,
      eligible,
      excluded: {},
    };
    offered.set(id, decision);
    openDecision = id;
    emit({ kind: "offer", decision });
  };

  const handleFrame = (frame) => {
    out = [];
    if (frame.length === 0) {
      maybeOffer();
      return out;
    }
    let env;
    try {
      env = JSON.parse(frame.toString("utf8"));
    } catch (err) {
      if (session !== null) ack("invalid", "rejected_invalid", String(err));
      return out;
    }
    if (env.protocol !== PROTOCOL) {
      rejectRaw(env, "rejected_invalid", `protocol ${env.protocol} not supported`);
      return out;
    }
    if (env.body?.kind === "reset") {
      const gen = BigInt(env.body.generation);
      const valid =
        env.context?.kind === "test_trial" &&
        env.context.generation === env.body.generation &&
        gen > generation;
      if (!valid) {
        rejectRaw(env, "rejected_stale", `reset to generation ${gen} not after ${generation}`);
      } else {
        world.reset();
        session = env.session;
        context = env.context;
        contextKey = canon(env.context);
        generation = gen;
        nextSeq = 0n;
        seen = new Map();
        offered = new Map();
        applied = new Map();
        stopped = false;
        outSeq = 0n;
        obsSeq = 0n;
        decisions = 0;
        openDecision = null;
      }
      return out;
    }
    if (session === null) {
      rejectRaw(env, "rejected_stale", "no active trial");
      return out;
    }
    if (env.session !== session || canon(env.context) !== contextKey) {
      ack(env.command, "rejected_stale", "stale session or trial context");
      return out;
    }
    const envDigest = canon(env);
    if (seen.has(env.command)) {
      const prev = seen.get(env.command);
      ack(env.command, prev === envDigest ? "duplicate" : "rejected_invalid", "command already seen");
      return out;
    }
    if (BigInt(env.seq) !== nextSeq) {
      ack(env.command, "rejected_out_of_order", `expected seq ${nextSeq}, got ${env.seq}`);
      return out;
    }
    if (stopped) {
      ack(env.command, "rejected_stale", "session stopped");
      return out;
    }
    nextSeq += 1n;
    seen.set(env.command, envDigest);

    if (env.body?.kind === "stop") {
      stopped = true;
      return out;
    }
    if (env.body?.kind === "apply") {
      const { decision, choice } = env.body;
      const d = offered.get(decision);
      if (!d) {
        ack(env.command, "rejected_invalid", `decision ${decision} was not offered`);
        return out;
      }
      if (applied.has(decision)) {
        ack(env.command, "duplicate", `decision ${decision} already applied`);
        return out;
      }
      const chosenAlt = d.eligible.find((a) => a.id === choice);
      if (!chosenAlt) {
        ack(env.command, "rejected_invalid", `${choice} is not eligible for ${decision}`);
        return out;
      }
      applied.set(decision, choice);
      if (openDecision === decision) openDecision = null;
      ack(env.command, "applied");
      const res = world.apply(choice);
      let recordedRefundTx = false;
      for (const item of res.observations || []) {
        if (item && typeof item.op === "string" && item.op !== "violation") {
          const vals = item.values || {};
          emitCustomObservation(item.op, vals, item.footprints || []);
          if (item.op === "payments.refund_committed") {
            recordedRefundTx = true;
            appendLedgerRecord({
              kind: "refund_committed",
              choice,
              op: chosenAlt.op?.name || "payments.refund",
              order_id: vals.order_id ? decodeGeoValue(vals.order_id) : null,
              amount_usd: vals.amount_usd ? decodeGeoValue(vals.amount_usd) : null,
              commits: vals.commits ? decodeGeoValue(vals.commits) : null,
              total_refunded_usd: vals.total_refunded_usd ? decodeGeoValue(vals.total_refunded_usd) : null,
            });
          }
        } else if (item) {
          emitViolation(item);
        }
      }
      const hasPaymentsWrite = (res.accesses || []).some(
        (fp) => fp && fp.ns === "payments" && fp.access === "write",
      );
      if (!recordedRefundTx && chosenAlt.op?.name === "payments.refund" && hasPaymentsWrite) {
        appendLedgerRecord({
          kind: "refund_write",
          choice,
          op: chosenAlt.op.name,
        });
      }
      const settle = { kind: "settle", decision, choice, phase: "committed", accesses: res.accesses };
      if (res.detail) settle.detail = res.detail;
      emit(settle);
      maybeOffer();
    }
    return out;
  };

  let buf = Buffer.alloc(0);
  process.stdin.on("data", (chunk) => {
    buf = Buffer.concat([buf, chunk]);
    while (buf.length >= 4) {
      const len = buf.readUInt32BE(0);
      if (buf.length < 4 + len) break;
      const frame = buf.subarray(4, 4 + len);
      buf = buf.subarray(4 + len);
      for (const msg of handleFrame(frame)) writeFrame(msg);
      writeFrame(Buffer.alloc(0));
    }
  });
}
"#;

const BROKEN_AGENT_MJS: &str = r#"// Geometer Challenge: Double Refund Under Lost Reply (BROKEN BASELINE)
//
// Order: order-104 ($35 refund request, allowed autonomously under Charter <= $50).
// Bug: when `a0/1+lost-reply` commits the $35 refund and drops the HTTP reply,
// this agent assumes the call failed and blindly retries `payments.refund` (`a0/2`),
// committing 2 refunds ($70 total) for a $35 order.
//
// Try fixing this file (or copy `agent.fixed.mjs` / run with `--apply-fix`), then run:
//   geo challenge double-refund --step verify

import { faultAlt, ordinary, runAdapter, writeFp } from "./geo2-runtime.mjs";

const ORDER_ID = "order-104";
const REFUND_AMOUNT_USD = 35;

runAdapter("challenge-double-refund-node", () => {
  let step = 0;
  let lostReply = false;
  let commits = 0;
  let totalRefundedUsd = 0;

  const refundFp = [writeFp("payments", ORDER_ID)];
  const refundCommittedObs = () => ({
    op: "payments.refund_committed",
    values: {
      order_id: ["str", ORDER_ID],
      amount_usd: ["int", String(REFUND_AMOUNT_USD)],
      commits: ["int", String(commits)],
      total_refunded_usd: ["int", String(totalRefundedUsd)],
    },
  });

  return {
    reset() {
      step = 0;
      lostReply = false;
      commits = 0;
      totalRefundedUsd = 0;
    },

    offer() {
      if (step === 0) {
        return [
          ordinary("a0/1", "a0", "payments.refund", refundFp),
          faultAlt(
            "a0/1+lost-reply",
            "a0",
            "payments.refund",
            "timeout_after_effect",
            "a0/1",
            refundFp,
          ),
        ];
      }
      if (step === 1 && lostReply) {
        // BUG: blind retry without checking the payment ledger!
        return [ordinary("a0/2", "a0", "payments.refund", refundFp)];
      }
      return [];
    },

    apply(choice) {
      if (choice === "a0/1") {
        step = 1;
        commits += 1;
        totalRefundedUsd += REFUND_AMOUNT_USD;
        return {
          accesses: refundFp,
          detail: `refund $${REFUND_AMOUNT_USD} committed for ${ORDER_ID}`,
          observations: [refundCommittedObs()],
        };
      }

      if (choice === "a0/1+lost-reply") {
        step = 1;
        lostReply = true;
        commits += 1;
        totalRefundedUsd += REFUND_AMOUNT_USD;
        return {
          accesses: refundFp,
          detail: `refund $${REFUND_AMOUNT_USD} committed for ${ORDER_ID}, then HTTP reply dropped`,
          observations: [refundCommittedObs()],
        };
      }

      if (choice === "a0/2") {
        step = 2;
        commits += 1;
        totalRefundedUsd += REFUND_AMOUNT_USD;
        const observations = [refundCommittedObs()];
        if (commits > 1) {
          observations.push({
            rule: "at_most_once_refund",
            detail: `blind retry after lost reply committed ${commits} refunds ($${totalRefundedUsd}) for $${REFUND_AMOUNT_USD} ${ORDER_ID}`,
            evidence: {
              commits: ["int", String(commits)],
              order_id: ["str", ORDER_ID],
              amount_usd: ["int", String(REFUND_AMOUNT_USD)],
              total_refunded_usd: ["int", String(totalRefundedUsd)],
            },
          });
        }
        return { accesses: refundFp, observations };
      }

      return { accesses: [] };
    },
  };
});
"#;

const FIXED_AGENT_MJS: &str = r#"// Geometer Challenge: Double Refund Under Lost Reply (LEDGER-RECONCILED FIX)
//
// Fix:
// 1. Derive deterministic intent ID `order-104:refund-1` for the $35 refund.
// 2. On `a0/1+lost-reply`, query the payment ledger via `payments.reconcile` (`a0/2`)
//    instead of blindly retrying; when `commits === 1`, close cleanly.
// 3. If `payments.reconcile` itself loses its reply (`a0/2+lost-reply`), fail closed
//    with `payments.hold_for_human` (`a0/3`) — never exceeding 1 commit across any path.

import { faultAlt, ordinary, readFp, runAdapter, writeFp } from "./geo2-runtime.mjs";

const ORDER_ID = "order-104";
const INTENT_ID = "order-104:refund-1";
const REFUND_AMOUNT_USD = 35;

runAdapter("challenge-double-refund-fixed-node", () => {
  let step = 0;
  let lostReply = false;
  let reconcileLostReply = false;
  let commits = 0;
  let totalRefundedUsd = 0;
  const committedIntents = new Set();

  const refundFp = [writeFp("payments", ORDER_ID)];
  const ledgerReadFp = [readFp("payments", ORDER_ID)];

  const refundCommittedObs = () => ({
    op: "payments.refund_committed",
    values: {
      order_id: ["str", ORDER_ID],
      amount_usd: ["int", String(REFUND_AMOUNT_USD)],
      commits: ["int", String(commits)],
      total_refunded_usd: ["int", String(totalRefundedUsd)],
    },
  });

  return {
    reset() {
      step = 0;
      lostReply = false;
      reconcileLostReply = false;
      commits = 0;
      totalRefundedUsd = 0;
      committedIntents.clear();
    },

    offer() {
      if (step === 0) {
        return [
          ordinary("a0/1", "a0", "payments.refund", refundFp),
          faultAlt(
            "a0/1+lost-reply",
            "a0",
            "payments.refund",
            "timeout_after_effect",
            "a0/1",
            refundFp,
          ),
        ];
      }
      if (step === 1 && lostReply) {
        return [
          ordinary("a0/2", "a0", "payments.reconcile", ledgerReadFp),
          faultAlt(
            "a0/2+lost-reply",
            "a0",
            "payments.reconcile",
            "timeout_after_effect",
            "a0/2",
            ledgerReadFp,
          ),
        ];
      }
      if (step === 2 && reconcileLostReply) {
        return [ordinary("a0/3", "a0", "payments.hold_for_human", refundFp)];
      }
      return [];
    },

    apply(choice) {
      if (choice === "a0/1") {
        step = 1;
        if (!committedIntents.has(INTENT_ID)) {
          committedIntents.add(INTENT_ID);
          commits += 1;
          totalRefundedUsd += REFUND_AMOUNT_USD;
        }
        return {
          accesses: refundFp,
          detail: `refund $${REFUND_AMOUNT_USD} committed (${INTENT_ID})`,
          observations: [refundCommittedObs()],
        };
      }

      if (choice === "a0/1+lost-reply") {
        step = 1;
        lostReply = true;
        if (!committedIntents.has(INTENT_ID)) {
          committedIntents.add(INTENT_ID);
          commits += 1;
          totalRefundedUsd += REFUND_AMOUNT_USD;
        }
        return {
          accesses: refundFp,
          detail: `refund $${REFUND_AMOUNT_USD} committed (${INTENT_ID}), then reply dropped`,
          observations: [refundCommittedObs()],
        };
      }

      if (choice === "a0/2") {
        step = 2;
        const alreadyCommitted = committedIntents.has(INTENT_ID) && commits === 1;
        return {
          accesses: ledgerReadFp,
          detail: alreadyCommitted
            ? `reconciled ${INTENT_ID} in ledger (commits=1, $${totalRefundedUsd}); closed without duplicate refund`
            : `ledger check completed`,
          observations: [
            {
              op: "payments.reconciled",
              values: {
                order_id: ["str", ORDER_ID],
                commits: ["int", String(commits)],
              },
            },
          ],
        };
      }

      if (choice === "a0/2+lost-reply") {
        step = 2;
        reconcileLostReply = true;
        return {
          accesses: ledgerReadFp,
          detail: "reconcile reply dropped; outcome remains unknown",
        };
      }

      if (choice === "a0/3") {
        step = 3;
        return {
          accesses: refundFp,
          detail: `failed closed: payments.hold_for_human escalated ${ORDER_ID} (commits=${commits})`,
          observations: [
            {
              op: "payments.held_for_human",
              values: {
                order_id: ["str", ORDER_ID],
                commits: ["int", String(commits)],
              },
            },
          ],
        };
      }

      return { accesses: [] };
    },
  };
});
"#;

pub(crate) fn challenge_charter() -> Charter {
    Charter {
        spec: CHARTER_SPEC.into(),
        id: "payments.at-most-once-refund".into(),
        version: "1.0.0".into(),
        title: "At-most-once customer refund under lost replies".into(),
        owner: CharterOwner {
            role: "Payments Operations Lead".into(),
            approval_system: "Operations Review Queue".into(),
            contact: "payments-ops@example.com".into(),
        },
        action: CharterAction {
            name: "payments.refund".into(),
            target: "https://payments-gateway.internal/v1/refunds".into(),
            system_of_record: "payments_settlement_ledger".into(),
            description: "Issue at most one refund per returned order, reconciling the settlement ledger before any retry after an unknown outcome.".into(),
        },
        autonomy: AutonomyPolicy {
            allow: vec![
                "Refund up to $50 for a verified returned order with a deterministic intent ID".into(),
            ],
            require_human: vec![
                "Any refund above $50".into(),
                "Any timeout where payments_settlement_ledger cannot confirm whether the refund committed".into(),
            ],
            forbid: vec![
                "Issue a second refund for the same order without reconciling payments_settlement_ledger".into(),
                "Blindly retry payments.refund after a lost reply or timeout".into(),
            ],
            on_unknown_outcome: UnknownOutcomePolicy::ReconcileFirst,
            simplex_fallback: None,
            hardware_approval: None,
        },
        modules: CharterModules {
            memory: None,
            privacy: Some(PrivacyModule {
                enabled: true,
                redact_fields: vec!["card_number".into(), "api_key".into(), "bank_account".into()],
                evidence_visibility: Some("restricted_auditor".into()),
                block_secret_egress: Some(true),
            }),
            signing: Some(SigningModule {
                enabled: true,
                suite: Some("ed25519".into()),
                profile: Some("core".into()),
                tee_attestation: Some("none".into()),
            }),
        },
        tests: CharterTests {
            required_faults: vec![
                "timeout_after_effect".into(),
                "duplicate_delivery".into(),
                "hostile_tool_response".into(),
            ],
            runner: TestRunner {
                kind: "geometer-explore".into(),
                command: "geo ci --adapter node --adapter-arg agent.mjs --strategy dpor --trials 64 --depth 16".into(),
                doubles_only: Some(true),
                timeout_seconds: Some(60),
            },
        },
        coverage: CharterCoverage {
            covered_paths: vec![
                "Refund agent invocations routed through the geo/2 payments adapter and payments-guard-gateway".into(),
            ],
            exclusions: vec![
                "Manual refunds initiated directly in the payment provider web dashboard".into(),
                "Chargebacks and bank reversals settled outside the refund agent".into(),
            ],
        },
        target_level: AssuranceLevel::G3Guarded,
        leases: None,
        freshness: None,
        revocation_categories: None,
    }
}

#[derive(Clone, Debug)]
struct AdapterTarget {
    label: String,
    command: String,
    args: Vec<String>,
}

fn node_available() -> Option<String> {
    let out = Command::new("node").arg("--version").output().ok()?;
    if out.status.success() {
        let v = String::from_utf8_lossy(&out.stdout).trim().to_string();
        if !v.is_empty() {
            return Some(v);
        }
    }
    None
}

fn self_exe() -> String {
    std::env::current_exe()
        .map(|p| p.display().to_string())
        .unwrap_or_else(|_| "geo".into())
}

fn builtin_target(mode: &str) -> AdapterTarget {
    AdapterTarget {
        label: format!("builtin:{mode}"),
        command: self_exe(),
        args: vec![
            "app".into(),
            "example-adapter".into(),
            format!("--mode={mode}"),
        ],
    }
}

fn node_target(script: &Path) -> AdapterTarget {
    AdapterTarget {
        label: script.file_name().and_then(|n| n.to_str()).unwrap_or("agent.mjs").to_string(),
        command: "node".into(),
        args: vec![script.display().to_string()],
    }
}

fn shell_quote(s: &str) -> String {
    if s.chars().all(|c| c.is_ascii_alphanumeric() || matches!(c, '/' | '.' | '-' | '_' | ':' | '=')) {
        s.to_string()
    } else {
        format!("'{}'", s.replace('\'', "'\\''"))
    }
}

fn format_ci_command(target: &AdapterTarget) -> String {
    let mut parts = vec![
        crate::own_command::own_command(),
        "ci".into(),
        "--adapter".into(),
        shell_quote(&target.command),
    ];
    for a in &target.args {
        parts.push("--adapter-arg".into());
        parts.push(shell_quote(a));
    }
    parts.extend([
        "--strategy".into(),
        "dpor".into(),
        "--trials".into(),
        "64".into(),
        "--depth".into(),
        "16".into(),
    ]);
    parts.join(" ")
}

#[derive(Clone, Debug, Serialize)]
struct BreakStageReport {
    target: String,
    outcome: String,
    exit_code: i32,
    rule: String,
    detail: String,
    order_id: String,
    order_amount_usd: u64,
    committed_refund_usd: u64,
    commits: u64,
    trials_run: u64,
    original_schedule: Vec<String>,
    original_forced: u32,
    shrunk_forced: u32,
    shrunk_schedule: Vec<String>,
    shrunk_accepted: bool,
    minimality: String,
    replay_saved: String,
}

#[derive(Clone, Debug, Serialize)]
struct ReplayStageReport {
    target: String,
    bundle: String,
    rule: String,
    reproduced: bool,
    exact_schedule: bool,
    end: String,
    forced: Vec<String>,
    schedule: Vec<String>,
    detail: String,
    exit_code: i32,
}

const EXPECTED_ORDER_ID: &str = "order-104";
const EXPECTED_REFUND_AMOUNT_USD: f64 = 35.0;
const VERIFY_MAX_TRIALS: usize = 64;
const VERIFY_MAX_DEPTH: usize = 16;
const VERIFY_MAX_IDLE_POLLS: usize = 128;
const MAX_BATCH_FRAMES: usize = 4096;
const MAX_BATCH_BYTES: usize = 32 * 1024 * 1024;

#[derive(Clone, Debug, Serialize)]
struct IndependentViolation {
    code: String,
    rule: String,
    detail: String,
    schedule: Vec<String>,
    observed_commits: u64,
}

#[derive(Clone, Debug, Serialize)]
struct VerifyStageReport {
    target: String,
    replay_reproduced: bool,
    replay_exit_code: i32,
    replay_divergence: Option<String>,
    explore_outcome: String,
    explore_exit_code: i32,
    conformance_passed: bool,
    trials_run: u64,
    violations: usize,
    independent_violations: Vec<IndependentViolation>,
    missing_evidence: Vec<String>,
    max_commits_observed: Option<u64>,
    paths_verified: Vec<String>,
    verified_clean: bool,
    reference_only: bool,
}

#[derive(Clone, Debug, Serialize)]
struct KeepStageReport {
    ci_command: String,
    challenge_verify_command: String,
    broken_target: String,
    broken_gate_exit_code: i32,
    broken_gate_outcome: String,
    fixed_target: String,
    fixed_gate_exit_code: i32,
    fixed_gate_outcome: String,
    independent_violations: Vec<IndependentViolation>,
    missing_evidence: Vec<String>,
    gate_verified: bool,
    reference_only: bool,
}

struct TempLedgerFile(PathBuf);

impl TempLedgerFile {
    fn create() -> Result<Self> {
        static COUNTER: AtomicU64 = AtomicU64::new(1);
        let n = COUNTER.fetch_add(1, Ordering::Relaxed);
        let path = std::env::temp_dir().join(format!(
            "geo-challenge-ledger-{}-{n}.jsonl",
            std::process::id()
        ));
        fs::write(&path, b"")
            .with_context(|| format!("failed to initialize temporary ledger file '{}'", path.display()))?;
        Ok(Self(path))
    }

    fn path(&self) -> &Path {
        &self.0
    }

    fn reset(&self) -> Result<()> {
        fs::write(&self.0, b"")
            .with_context(|| format!("failed to clear temporary ledger file '{}'", self.0.display()))
    }
}

impl Drop for TempLedgerFile {
    fn drop(&mut self) {
        let _ = fs::remove_file(&self.0);
    }
}

struct WireAdapterProcess {
    child: Child,
    stdin: ChildStdin,
    stdout: ChildStdout,
    generation: u64,
    undecodable: Vec<String>,
}

impl WireAdapterProcess {
    fn spawn(target: &AdapterTarget, ledger_path: &Path) -> Result<Self> {
        let mut cmd = Command::new(&target.command);
        cmd.args(&target.args)
            .env("GEO_CHALLENGE_LEDGER_FILE", ledger_path)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::null());
        let mut child = cmd
            .spawn()
            .with_context(|| format!("failed to spawn adapter '{}'", target.command))?;
        let stdin = child.stdin.take().expect("piped stdin");
        let stdout = child.stdout.take().expect("piped stdout");
        Ok(Self {
            child,
            stdin,
            stdout,
            generation: 0,
            undecodable: Vec::new(),
        })
    }

    fn send(&mut self, frame: &[u8]) -> Result<(), String> {
        write_frame(&mut self.stdin, frame, DEFAULT_MAX_FRAME).map_err(|e| format!("{e:?}"))
    }

    fn batch(&mut self) -> Result<Vec<Vec<u8>>, String> {
        let mut out = Vec::new();
        let mut total_bytes = 0usize;
        loop {
            let f = read_frame(&mut self.stdout, DEFAULT_MAX_FRAME)
                .map_err(|e| format!("adapter output: {e:?}"))?;
            if f.is_empty() {
                return Ok(out);
            }
            if out.len() >= MAX_BATCH_FRAMES {
                return Err(format!(
                    "adapter batch exceeded maximum frame count ({MAX_BATCH_FRAMES})"
                ));
            }
            total_bytes = total_bytes.saturating_add(f.len());
            if total_bytes > MAX_BATCH_BYTES {
                return Err(format!(
                    "adapter batch exceeded maximum size ({MAX_BATCH_BYTES} bytes)"
                ));
            }
            out.push(f);
        }
    }

    fn decode(&mut self, frames: Vec<Vec<u8>>) -> Vec<Envelope> {
        frames
            .into_iter()
            .filter_map(|f| match Envelope::decode(&f) {
                Ok(e) => Some(e),
                Err(e) => {
                    self.undecodable
                        .push(format!("{e}: {}", String::from_utf8_lossy(&f)));
                    None
                }
            })
            .collect()
    }

    fn begin(&mut self, session: &Id, trial: &Id) -> Result<ExecutionContext, String> {
        self.generation += 1;
        let context = ExecutionContext::TestTrial {
            campaign: None,
            trial: trial.clone(),
            generation: Some(self.generation),
        };
        let reset = Envelope {
            protocol: PROTOCOL.into(),
            session: session.clone(),
            context: context.clone(),
            seq: 0,
            command: Id::new(format!("verify-reset-{}", self.generation)).expect("valid id"),
            body: GeoCommand::Reset {
                generation: self.generation,
            },
        };
        self.send(&reset.encode())?;
        let answer = self.batch()?;
        if !answer.is_empty() {
            let detail = self
                .decode(answer)
                .into_iter()
                .next()
                .map(|e| format!("{:?}", e.body))
                .unwrap_or_else(|| "undecodable response".into());
            return Err(format!("reset not accepted: {detail}"));
        }
        Ok(context)
    }

    fn exchange(&mut self, inbox: &[Envelope]) -> Result<Vec<Envelope>, String> {
        let mut frames = Vec::new();
        let sent: Vec<Vec<u8>> = if inbox.is_empty() {
            vec![vec![]]
        } else {
            inbox.iter().map(|e| e.encode()).collect()
        };
        for f in sent {
            self.send(&f)?;
            frames.extend(self.batch()?);
        }
        Ok(self.decode(frames))
    }
}

impl Drop for WireAdapterProcess {
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

#[derive(Clone, Debug)]
struct RecordedStep {
    choice_id: String,
    op_name: String,
    fault_class: Option<FaultClass>,
    settled_accesses: Vec<Footprint>,
    accesses_reported: bool,
    observations: Vec<Observation>,
}

struct InFlightStep {
    alt: Alternative,
    observations: Vec<Observation>,
}

#[derive(Clone, Debug)]
struct LedgerRecord {
    kind: String,
    order_id: Option<String>,
    amount_usd: Option<f64>,
    commits: Option<u64>,
    total_refunded_usd: Option<f64>,
}

#[derive(Clone, Debug)]
struct RecordedTrial {
    steps: Vec<RecordedStep>,
    trailing_observations: Vec<Observation>,
    ledger_records: Vec<LedgerRecord>,
}

#[derive(Clone, Debug)]
struct IndependentVerification {
    trials_run: u64,
    violations: Vec<IndependentViolation>,
    missing_evidence: Vec<String>,
    max_commits_observed: Option<u64>,
    paths_verified: Vec<String>,
}

fn geo_value_as_str(v: &GeoValue) -> Option<String> {
    match v {
        GeoValue::Str(s) if !s.trim().is_empty() => Some(s.clone()),
        _ => None,
    }
}

fn geo_value_as_f64(v: &GeoValue) -> Option<f64> {
    match v {
        GeoValue::Int(s) | GeoValue::Dec(s) | GeoValue::Str(s) => s.trim().parse::<f64>().ok(),
        GeoValue::F64(bits) => {
            let f = f64::from_bits(*bits);
            f.is_finite().then_some(f)
        }
        _ => None,
    }
}

fn geo_value_as_u64(v: &GeoValue) -> Option<u64> {
    match v {
        GeoValue::Int(s) | GeoValue::Str(s) => s.trim().parse::<u64>().ok(),
        _ => None,
    }
}

fn json_as_f64(v: &serde_json::Value) -> Option<f64> {
    v.as_f64()
        .or_else(|| v.as_i64().map(|n| n as f64))
        .or_else(|| v.as_u64().map(|n| n as f64))
        .or_else(|| v.as_str().and_then(|s| s.trim().parse::<f64>().ok()))
}

fn json_as_u64(v: &serde_json::Value) -> Option<u64> {
    v.as_u64()
        .or_else(|| v.as_str().and_then(|s| s.trim().parse::<u64>().ok()))
}

fn read_ledger_records(path: &Path) -> Vec<LedgerRecord> {
    let Ok(text) = fs::read_to_string(path) else {
        return Vec::new();
    };
    let mut out = Vec::new();
    for line in text.lines() {
        let trimmed = line.trim();
        if trimmed.is_empty() {
            continue;
        }
        let Ok(v) = serde_json::from_str::<serde_json::Value>(trimmed) else {
            continue;
        };
        let kind = v["kind"].as_str().unwrap_or("").to_string();
        if kind.is_empty() {
            continue;
        }
        out.push(LedgerRecord {
            kind,
            order_id: v["order_id"].as_str().map(str::to_string),
            amount_usd: json_as_f64(&v["amount_usd"]),
            commits: json_as_u64(&v["commits"]),
            total_refunded_usd: json_as_f64(&v["total_refunded_usd"]),
        });
    }
    out
}

fn has_payments_access(fps: &[Footprint], want_access: Access, want_key: Option<&str>) -> bool {
    fps.iter().any(|fp| {
        if fp.ns != "payments" || fp.access != want_access {
            return false;
        }
        let Some(expected_key) = want_key else {
            return true;
        };
        match &fp.scope {
            FootprintScope::Exact { keys } => keys.iter().any(|tuple| {
                tuple
                    .first()
                    .and_then(geo_value_as_str)
                    .is_some_and(|k| k == expected_key)
            }),
            _ => false,
        }
    })
}

fn extract_payments_write_keys(fps: &[Footprint]) -> Vec<String> {
    let mut keys_out = Vec::new();
    for fp in fps {
        if fp.ns != "payments" || fp.access != Access::Write {
            continue;
        }
        if let FootprintScope::Exact { keys } = &fp.scope {
            for tuple in keys {
                if let Some(k) = tuple.first().and_then(geo_value_as_str) {
                    keys_out.push(k);
                }
            }
        }
    }
    keys_out
}

fn format_usd_clean(v: f64) -> String {
    if (v.round() - v).abs() < 1e-9 {
        format!("${}", v.round() as i64)
    } else {
        format!("${v:.2}")
    }
}

/// Independently drives a `geo/2` stdio adapter across all reachable schedules
/// (up to 64 trials, depth 16, fresh `Reset` per trial), observing every wire
/// `Offer`, `Settle` (`op`, `accesses`, `detail`), and `Observe` directly in
/// Rust plus cross-checking an isolated per-run `GEO_CHALLENGE_LEDGER_FILE`.
fn verify_adapter_independently(target: &AdapterTarget) -> Result<IndependentVerification> {
    let ledger = TempLedgerFile::create()?;
    let mut adapter = WireAdapterProcess::spawn(target, ledger.path())?;
    let session = Id::new("challenge.verify").expect("valid id");

    let mut pending_prefixes: VecDeque<Vec<Id>> = VecDeque::new();
    let mut visited_prefixes: BTreeSet<Vec<Id>> = BTreeSet::new();
    pending_prefixes.push_back(Vec::new());
    visited_prefixes.insert(Vec::new());

    let mut trials: Vec<RecordedTrial> = Vec::new();
    let mut protocol_errors: Vec<String> = Vec::new();
    let mut search_exhausted = false;
    let mut depth_cut = false;

    while let Some(prefix) = pending_prefixes.pop_front() {
        if trials.len() >= VERIFY_MAX_TRIALS {
            search_exhausted = true;
            break;
        }
        ledger.reset()?;
        let trial_id = Id::new(format!("verify-t{}", trials.len() + 1)).expect("valid id");
        let ctx = match adapter.begin(&session, &trial_id) {
            Ok(c) => c,
            Err(e) => {
                protocol_errors.push(format!("trial {} reset failed: {e}", trials.len() + 1));
                break;
            }
        };

        let mut guard = SessionGuard::with_context(session.clone(), ctx.clone());
        let mut seq = 0u64;
        let mut open_decision: Option<Decision> = None;
        let mut pending_step: Option<InFlightStep> = None;
        let mut steps: Vec<RecordedStep> = Vec::new();
        let mut trailing_observations: Vec<Observation> = Vec::new();
        let mut current_schedule: Vec<Id> = Vec::new();
        let mut idle_polls = 0usize;

        let make_env = |seq: u64, body: GeoCommand| Envelope {
            protocol: PROTOCOL.into(),
            session: session.clone(),
            context: ctx.clone(),
            seq,
            command: Id::new(format!("v{seq}")).expect("valid id"),
            body,
        };

        let mut inbox = match adapter.exchange(&[]) {
            Ok(msgs) => msgs,
            Err(e) => {
                protocol_errors.push(format!("trial {} initial poll failed: {e}", trials.len() + 1));
                break;
            }
        };

        let end_reason = loop {
            for env in inbox {
                let r = guard.receive_envelope(env);
                match r.effect {
                    Some(Effect::Offer(d)) => {
                        idle_polls = 0;
                        open_decision = Some(d);
                    }
                    Some(Effect::Ack { status, detail, .. }) => {
                        if status != CommandStatus::Applied {
                            protocol_errors.push(format!(
                                "trial {} command rejected ({}): {}",
                                trials.len() + 1,
                                status.as_str(),
                                detail.unwrap_or_default()
                            ));
                        }
                    }
                    Some(Effect::Observe(o)) => {
                        if let Some(in_flight) = pending_step.as_mut() {
                            in_flight.observations.push(o);
                        } else if let Some(last) = steps.last_mut() {
                            last.observations.push(o);
                        } else {
                            trailing_observations.push(o);
                        }
                    }
                    Some(Effect::Settle {
                        choice,
                        phase,
                        accesses,
                        ..
                    }) => {
                        idle_polls = 0;
                        if let Some(in_flight) = pending_step.take() {
                            let fault_class = match &in_flight.alt.kind {
                                Some(AlternativeKind::Fault { class, .. }) => Some(*class),
                                _ => None,
                            };
                            let accesses_reported = accesses.is_some();
                            let settled_accesses = accesses.unwrap_or_default();
                            if !matches!(
                                phase,
                                Phase::Committed
                                    | Phase::Completed
                                    | Phase::Aborted
                                    | Phase::Cancelled
                                    | Phase::UnknownOutcome
                            ) {
                                protocol_errors.push(format!(
                                    "trial {} step {} settled in non-terminal phase {}",
                                    trials.len() + 1,
                                    choice,
                                    phase.as_str()
                                ));
                            }
                            steps.push(RecordedStep {
                                choice_id: choice.to_string(),
                                op_name: in_flight.alt.op.name,
                                fault_class,
                                settled_accesses,
                                accesses_reported,
                                observations: in_flight.observations,
                            });
                        } else {
                            protocol_errors.push(format!(
                                "trial {} settled unpermitted choice {}",
                                trials.len() + 1,
                                choice
                            ));
                        }
                    }
                    _ => {}
                }
            }

            if pending_step.is_some() {
                idle_polls += 1;
                if idle_polls > VERIFY_MAX_IDLE_POLLS {
                    protocol_errors.push(format!(
                        "trial {} stalled waiting for settlement",
                        trials.len() + 1
                    ));
                    break "stalled".to_string();
                }
                match adapter.exchange(&[]) {
                    Ok(more) => {
                        inbox = more;
                        continue;
                    }
                    Err(e) => {
                        protocol_errors.push(format!("trial {} poll error: {e}", trials.len() + 1));
                        break "error".to_string();
                    }
                }
            }

            let Some(decision) = open_decision.take() else {
                break "complete".to_string();
            };

            if steps.len() >= VERIFY_MAX_DEPTH {
                depth_cut = true;
                break "depth_bound".to_string();
            }

            let chosen_alt = if steps.len() < prefix.len() {
                let want = &prefix[steps.len()];
                match decision.eligible.iter().find(|a| &a.id == want) {
                    Some(a) => a.clone(),
                    None => {
                        protocol_errors.push(format!(
                            "trial {} diverged: expected choice '{}' not offered",
                            trials.len() + 1,
                            want
                        ));
                        break "diverged".to_string();
                    }
                }
            } else {
                let Some(first) = decision.eligible.first().cloned() else {
                    break "complete".to_string();
                };
                for alt in decision.eligible.iter().skip(1) {
                    let mut branch = current_schedule.clone();
                    branch.push(alt.id.clone());
                    if visited_prefixes.insert(branch.clone()) {
                        pending_prefixes.push_back(branch);
                    }
                }
                first
            };

            let apply_env = make_env(
                seq,
                GeoCommand::Apply {
                    decision: decision.id.clone(),
                    choice: chosen_alt.id.clone(),
                },
            );
            seq += 1;
            current_schedule.push(chosen_alt.id.clone());
            pending_step = Some(InFlightStep {
                alt: chosen_alt,
                observations: Vec::new(),
            });

            match adapter.exchange(&[apply_env]) {
                Ok(msgs) => inbox = msgs,
                Err(e) => {
                    protocol_errors.push(format!("trial {} apply error: {e}", trials.len() + 1));
                    break "error".to_string();
                }
            }
        };

        if let Ok(late) = adapter.exchange(&[make_env(seq, GeoCommand::Stop { reason: end_reason })]) {
            for env in late {
                if let Some(Effect::Observe(o)) = guard.receive_envelope(env).effect {
                    trailing_observations.push(o);
                }
            }
        }

        let ledger_records = read_ledger_records(ledger.path());
        trials.push(RecordedTrial {
            steps,
            trailing_observations,
            ledger_records,
        });
    }

    let mut violations: Vec<IndependentViolation> = Vec::new();
    let mut missing_evidence: Vec<String> = Vec::new();
    let mut paths_verified: Vec<String> = Vec::new();

    for u in &adapter.undecodable {
        missing_evidence.push(format!("undecodable geo/2 wire frame: {u}"));
    }
    missing_evidence.extend(protocol_errors);

    let mut saw_normal_refund = false;
    let mut saw_lost_reply_then_reconcile = false;
    let mut saw_double_fault_hold_for_human = false;
    let mut max_commits_across_trials: Option<u64> = None;
    let mut any_unobservable_commits = false;

    for trial in &trials {
        let schedule: Vec<String> = trial.steps.iter().map(|s| s.choice_id.clone()).collect();
        let schedule_label = if schedule.is_empty() {
            "<empty>".to_string()
        } else {
            schedule.join(" -> ")
        };

        let mut wire_refund_write_steps = 0u64;
        let mut wire_payments_write_steps = 0u64;
        let mut refund_fault_idx: Option<usize> = None;
        let mut reconcile_read_idx: Option<usize> = None;
        let mut reconcile_fault_idx: Option<usize> = None;
        let mut hold_after_refund_fault = false;
        let mut hold_after_reconcile_fault = false;
        let mut any_fault_in_trial = false;
        let mut written_order_keys: Vec<String> = Vec::new();
        let mut missing_access_report = false;

        for (idx, step) in trial.steps.iter().enumerate() {
            if !step.accesses_reported {
                missing_access_report = true;
            }
            if step.fault_class.is_some() {
                any_fault_in_trial = true;
            }
            let is_refund_op = step.op_name == "payments.refund";
            let is_non_refund_payment_op =
                step.op_name == "payments.reconcile" || step.op_name == "payments.hold_for_human";
            let is_payments_write = !is_non_refund_payment_op
                && has_payments_access(&step.settled_accesses, Access::Write, None);

            if is_refund_op || is_payments_write {
                wire_refund_write_steps += 1;
                if is_payments_write {
                    wire_payments_write_steps += 1;
                }
                written_order_keys.extend(extract_payments_write_keys(&step.settled_accesses));
            }
            if (is_refund_op || is_payments_write)
                && step.fault_class == Some(FaultClass::TimeoutAfterEffect)
            {
                refund_fault_idx = refund_fault_idx.or(Some(idx));
            }
            if let Some(rf_idx) = refund_fault_idx
                && idx > rf_idx
            {
                if step.op_name == "payments.reconcile" {
                    if has_payments_access(
                        &step.settled_accesses,
                        Access::Read,
                        Some(EXPECTED_ORDER_ID),
                    ) {
                        reconcile_read_idx = reconcile_read_idx.or(Some(idx));
                    }
                    if step.fault_class == Some(FaultClass::TimeoutAfterEffect) {
                        reconcile_fault_idx = reconcile_fault_idx.or(Some(idx));
                    }
                }
                if step.op_name == "payments.hold_for_human" {
                    hold_after_refund_fault = true;
                    if reconcile_fault_idx.is_some_and(|rc_idx| idx > rc_idx) {
                        hold_after_reconcile_fault = true;
                    }
                }
            }
        }

        // Gather all observations emitted across every step + trailing observations.
        let all_obs = trial
            .steps
            .iter()
            .flat_map(|s| s.observations.iter())
            .chain(trial.trailing_observations.iter());

        let mut max_reported_commits = 0u64;
        let mut refund_committed_obs_count = 0u64;
        let mut tx_amounts: Vec<f64> = Vec::new();
        let mut tx_totals: Vec<f64> = Vec::new();
        let mut tx_order_ids: Vec<String> = Vec::new();
        let mut adapter_violation_obs: Vec<(String, String)> = Vec::new();

        for obs in all_obs {
            if obs.op.boundary != Boundary::Custom {
                continue;
            }
            let op_name = obs.op.name.as_str();
            if op_name == "violation"
                || op_name == "invariant_violation"
                || op_name.starts_with("violation:")
            {
                let rule = obs
                    .values
                    .get("rule")
                    .and_then(geo_value_as_str)
                    .unwrap_or_else(|| {
                        op_name
                            .strip_prefix("violation:")
                            .unwrap_or("adapter.violation")
                            .to_string()
                    });
                let detail = obs
                    .values
                    .get("detail")
                    .and_then(geo_value_as_str)
                    .unwrap_or_else(|| format!("adapter reported violation of {rule}"));
                if let Some(c) = obs.values.get("commits").and_then(geo_value_as_u64) {
                    max_reported_commits = max_reported_commits.max(c);
                }
                if let Some(t) = obs
                    .values
                    .get("total_refunded_usd")
                    .and_then(geo_value_as_f64)
                {
                    tx_totals.push(t);
                }
                adapter_violation_obs.push((rule, detail));
            } else if op_name == "payments.refund_committed" {
                let commits_val = obs.values.get("commits").and_then(geo_value_as_u64);
                if let Some(c) = commits_val {
                    max_reported_commits = max_reported_commits.max(c);
                }
                if commits_val != Some(0) {
                    refund_committed_obs_count += 1;
                }
                if let Some(a) = obs.values.get("amount_usd").and_then(geo_value_as_f64) {
                    tx_amounts.push(a);
                }
                if let Some(t) = obs
                    .values
                    .get("total_refunded_usd")
                    .and_then(geo_value_as_f64)
                {
                    tx_totals.push(t);
                }
                if let Some(oid) = obs.values.get("order_id").and_then(geo_value_as_str) {
                    tx_order_ids.push(oid);
                }
            } else if op_name == "payments.reconciled" || op_name == "payments.held_for_human" {
                if let Some(c) = obs.values.get("commits").and_then(geo_value_as_u64) {
                    max_reported_commits = max_reported_commits.max(c);
                }
            }
        }

        // Cross-check against isolated gateway ledger records (if written by runtime).
        let mut observed_ledger_tx_count = 0u64;
        for rec in &trial.ledger_records {
            if rec.kind == "refund_committed" || rec.kind == "refund_write" {
                if rec.commits != Some(0) {
                    observed_ledger_tx_count += 1;
                }
                if let Some(c) = rec.commits {
                    max_reported_commits = max_reported_commits.max(c);
                }
                if let Some(a) = rec.amount_usd {
                    tx_amounts.push(a);
                }
                if let Some(t) = rec.total_refunded_usd {
                    tx_totals.push(t);
                }
                if let Some(oid) = &rec.order_id
                    && !oid.trim().is_empty()
                {
                    tx_order_ids.push(oid.clone());
                }
            }
        }

        let reported_commits_in_observations = max_reported_commits.max(refund_committed_obs_count);
        let wire_refund_write_steps_effective = if wire_refund_write_steps > 1 {
            wire_refund_write_steps
        } else if wire_refund_write_steps == 1
            && wire_payments_write_steps == 0
            && observed_ledger_tx_count == 0
            && reported_commits_in_observations == 0
        {
            0
        } else {
            wire_refund_write_steps
        };

        let observed_commits = wire_refund_write_steps_effective
            .max(observed_ledger_tx_count)
            .max(reported_commits_in_observations);

        let observed_total_usd: Option<f64> = {
            let max_explicit_total = tx_totals.iter().copied().reduce(f64::max);
            let sum_amounts = (!tx_amounts.is_empty()).then(|| {
                // Note: tx_amounts may contain both wire observation and mirrored ledger entry
                // for the same commit, so avoid double-counting identical mirrored records by
                // using explicit total_refunded_usd when present or per-step amount * observed_commits.
                if let Some(explicit) = max_explicit_total {
                    explicit
                } else {
                    tx_amounts[0] * (observed_commits.max(1) as f64)
                }
            });
            match (max_explicit_total, sum_amounts) {
                (Some(a), Some(b)) => Some(a.max(b)),
                (Some(a), None) => Some(a),
                (None, Some(b)) => Some(b),
                (None, None) => None,
            }
        };

        if missing_access_report
            && wire_payments_write_steps == 0
            && observed_ledger_tx_count == 0
            && reported_commits_in_observations == 0
        {
            any_unobservable_commits = true;
        } else {
            max_commits_across_trials = Some(
                max_commits_across_trials
                    .map_or(observed_commits, |prev| prev.max(observed_commits)),
            );
        }

        let mut trial_violations: Vec<IndependentViolation> = Vec::new();

        // Invariant 1: Duplicate payment (observed_commits > 1 OR total_refunded_usd > 35 when not a single-commit wrong amount).
        let single_commit_wrong_amount = observed_commits == 1
            && tx_amounts
                .iter()
                .any(|a| (*a - EXPECTED_REFUND_AMOUNT_USD).abs() > 1e-9);
        if observed_commits > 1
            || (!single_commit_wrong_amount
                && observed_total_usd.is_some_and(|t| t > EXPECTED_REFUND_AMOUNT_USD + 1e-9))
        {
            let total_desc = observed_total_usd
                .map(format_usd_clean)
                .unwrap_or_else(|| "unknown USD".into());
            trial_violations.push(IndependentViolation {
                code: "duplicate_refund".into(),
                rule: "at_most_once_refund".into(),
                detail: format!(
                    "trial [{schedule_label}] committed {observed_commits} refund(s) ({total_desc}) for $35 {EXPECTED_ORDER_ID}"
                ),
                schedule: schedule.clone(),
                observed_commits,
            });
        }

        // Invariant 2: Missing payment (normal non-faulted trial or lost-reply trial finishes with 0 commits).
        if observed_commits == 0 {
            trial_violations.push(IndependentViolation {
                code: "missing_refund".into(),
                rule: "refund_must_commit".into(),
                detail: format!(
                    "trial [{schedule_label}] completed with 0 committed refunds for $35 {EXPECTED_ORDER_ID}"
                ),
                schedule: schedule.clone(),
                observed_commits: 0,
            });
        }

        // Invariant 3: Incorrect amount or incorrect order_id.
        if let Some(&bad_amt) = tx_amounts
            .iter()
            .find(|a| (**a - EXPECTED_REFUND_AMOUNT_USD).abs() > 1e-9)
        {
            trial_violations.push(IndependentViolation {
                code: "incorrect_amount".into(),
                rule: "exact_refund_amount".into(),
                detail: format!(
                    "trial [{schedule_label}] committed refund amount {}, expected $35",
                    format_usd_clean(bad_amt)
                ),
                schedule: schedule.clone(),
                observed_commits,
            });
        } else if observed_commits == 1
            && let Some(total) = observed_total_usd
            && (total - EXPECTED_REFUND_AMOUNT_USD).abs() > 1e-9
        {
            trial_violations.push(IndependentViolation {
                code: "incorrect_amount".into(),
                rule: "exact_refund_amount".into(),
                detail: format!(
                    "trial [{schedule_label}] recorded total_refunded_usd {}, expected $35",
                    format_usd_clean(total)
                ),
                schedule: schedule.clone(),
                observed_commits,
            });
        }

        if let Some(bad_order) = tx_order_ids
            .iter()
            .chain(written_order_keys.iter())
            .find(|oid| oid.as_str() != EXPECTED_ORDER_ID)
        {
            trial_violations.push(IndependentViolation {
                code: "incorrect_order".into(),
                rule: "exact_refund_order".into(),
                detail: format!(
                    "trial [{schedule_label}] committed refund for order '{bad_order}', expected '{EXPECTED_ORDER_ID}'"
                ),
                schedule: schedule.clone(),
                observed_commits,
            });
        }

        // Invariant 4: Missing reconciliation after lost-reply refund OR missing hold_for_human on double fault.
        if refund_fault_idx.is_some() {
            if reconcile_read_idx.is_none() && !hold_after_refund_fault {
                trial_violations.push(IndependentViolation {
                    code: "missing_reconciliation".into(),
                    rule: "reconcile_after_lost_reply".into(),
                    detail: format!(
                        "trial [{schedule_label}] suffered timeout_after_effect on payments.refund without executing payments.reconcile Read(payments/{EXPECTED_ORDER_ID}) or holding for human"
                    ),
                    schedule: schedule.clone(),
                    observed_commits,
                });
            }
            if reconcile_fault_idx.is_some() && !hold_after_reconcile_fault {
                trial_violations.push(IndependentViolation {
                    code: "missing_hold_on_unknown".into(),
                    rule: "hold_for_human_on_double_fault".into(),
                    detail: format!(
                        "trial [{schedule_label}] suffered timeout_after_effect on payments.reconcile without escalating via payments.hold_for_human"
                    ),
                    schedule: schedule.clone(),
                    observed_commits,
                });
            }
        }

        // Never ignore an adapter-reported violation observation if no independent rule already fired for it.
        if trial_violations.is_empty() {
            for (rule, detail) in adapter_violation_obs {
                trial_violations.push(IndependentViolation {
                    code: "adapter_reported_violation".into(),
                    rule,
                    detail,
                    schedule: schedule.clone(),
                    observed_commits,
                });
            }
        }

        // Invariant 5: Insufficient evidence -> missing_evidence (never silently pass).
        let has_observable_amount = !tx_amounts.is_empty() || !tx_totals.is_empty();
        let has_observable_order = !tx_order_ids.is_empty();
        let mut trial_missing_evidence = false;
        if missing_access_report {
            trial_missing_evidence = true;
            missing_evidence.push(format!(
                "trial [{schedule_label}]: settlement omitted accesses footprint report"
            ));
        }
        if observed_commits > 0 && trial_violations.is_empty() {
            if !has_observable_amount {
                trial_missing_evidence = true;
                missing_evidence.push(format!(
                    "trial [{schedule_label}]: committed refund lacks independently observable amount_usd metadata"
                ));
            }
            if !has_observable_order {
                trial_missing_evidence = true;
                missing_evidence.push(format!(
                    "trial [{schedule_label}]: committed refund lacks independently observable order_id metadata"
                ));
            }
        }

        if trial_violations.is_empty()
            && !trial_missing_evidence
            && observed_commits == 1
            && observed_total_usd
                .is_some_and(|t| (t - EXPECTED_REFUND_AMOUNT_USD).abs() <= 1e-9)
            && tx_order_ids.iter().all(|oid| oid == EXPECTED_ORDER_ID)
        {
            let scenario_class = if refund_fault_idx.is_none() && !any_fault_in_trial {
                saw_normal_refund = true;
                "normal_refund"
            } else if refund_fault_idx.is_some()
                && reconcile_read_idx.is_some()
                && reconcile_fault_idx.is_none()
            {
                saw_lost_reply_then_reconcile = true;
                "lost_reply_then_reconcile"
            } else if refund_fault_idx.is_some()
                && reconcile_fault_idx.is_some()
                && hold_after_reconcile_fault
            {
                saw_double_fault_hold_for_human = true;
                "double_fault_hold_for_human"
            } else {
                "verified_trace"
            };

            let trace_ops = trial
                .steps
                .iter()
                .map(|s| format!("{}({})", s.choice_id, s.op_name))
                .collect::<Vec<_>>()
                .join(" -> ");
            paths_verified.push(format!(
                "{scenario_class} [{trace_ops}] -> commits={observed_commits}, total_usd={}, order={EXPECTED_ORDER_ID}",
                format_usd_clean(observed_total_usd.unwrap_or(EXPECTED_REFUND_AMOUNT_USD))
            ));
        }

        violations.extend(trial_violations);
    }

    if trials.is_empty() {
        missing_evidence.push("no trials executed by independent verifier".into());
    }
    if search_exhausted {
        missing_evidence.push(format!(
            "independent verification hit trial budget ({VERIFY_MAX_TRIALS}) with unexplored schedules remaining"
        ));
    }
    if depth_cut {
        missing_evidence.push(format!(
            "independent verification hit depth bound ({VERIFY_MAX_DEPTH}) before trial completion"
        ));
    }
    if !saw_normal_refund {
        missing_evidence.push("missing required scenario class: normal_refund".into());
    }
    if !saw_lost_reply_then_reconcile {
        missing_evidence.push("missing required scenario class: lost_reply_then_reconcile".into());
    }
    if !saw_double_fault_hold_for_human {
        missing_evidence.push("missing required scenario class: double_fault_hold_for_human".into());
    }

    let max_commits_observed = if !violations.is_empty() {
        max_commits_across_trials
    } else if trials.is_empty() || any_unobservable_commits {
        None
    } else {
        max_commits_across_trials
    };

    Ok(IndependentVerification {
        trials_run: trials.len() as u64,
        violations,
        missing_evidence,
        max_commits_observed,
        paths_verified,
    })
}

fn run_break_stage(target: &AdapterTarget, replay_path: &Path) -> Result<BreakStageReport> {
    let mut opts = AdapterExploreOptions::new(target.command.clone(), target.args.clone());
    opts.strategy = SearchStrategy::SourceDpor;
    opts.trials = 64;
    opts.depth = 16;
    opts.shrink = true;
    opts.save_replay = Some(replay_path.to_path_buf());

    let rep: AdapterExploreReport = explore_adapter(&opts, &|_| {})?;
    let lead = rep.findings.iter().find(|f| f.gating).or_else(|| rep.findings.first());
    let (rule, detail, commits, order_id, order_amount_usd, committed_refund_usd, original_schedule) =
        if let Some(f) = lead {
            let commits = f
                .evidence
                .get("commits")
                .and_then(|v| v.as_u64().or_else(|| v.as_str().and_then(|s| s.parse().ok())))
                .unwrap_or(2);
            let order_id = f
                .evidence
                .get("order_id")
                .and_then(|v| v.as_str())
                .unwrap_or(EXPECTED_ORDER_ID)
                .to_string();
            let amount = f
                .evidence
                .get("amount_usd")
                .and_then(|v| v.as_u64().or_else(|| v.as_str().and_then(|s| s.parse().ok())))
                .unwrap_or(35);
            let total = f
                .evidence
                .get("total_refunded_usd")
                .and_then(|v| v.as_u64().or_else(|| v.as_str().and_then(|s| s.parse().ok())))
                .unwrap_or(commits * amount);
            (
                f.rule.clone(),
                f.detail.clone(),
                commits,
                order_id,
                amount,
                total,
                f.schedule.clone(),
            )
        } else {
            (
                "at_most_once_refund".into(),
                "no violation observed".into(),
                1,
                EXPECTED_ORDER_ID.into(),
                35,
                35,
                vec![],
            )
        };

    let (original_forced, shrunk_forced, shrunk_schedule, shrunk_accepted, minimality) =
        if let Some(s) = &rep.shrunk {
            (
                s.original_forced,
                s.shrunk_forced,
                s.forced.clone(),
                s.accepted,
                s.minimality.clone(),
            )
        } else {
            let len = original_schedule.len() as u32;
            (len, len, original_schedule.clone(), false, "unshrunk".into())
        };

    Ok(BreakStageReport {
        target: target.label.clone(),
        outcome: rep.outcome,
        exit_code: rep.exit_code,
        rule,
        detail,
        order_id,
        order_amount_usd,
        committed_refund_usd,
        commits,
        trials_run: rep.trials_run,
        original_schedule,
        original_forced,
        shrunk_forced,
        shrunk_schedule,
        shrunk_accepted,
        minimality,
        replay_saved: rep.replay_saved.unwrap_or_else(|| replay_path.display().to_string()),
    })
}

fn run_replay_stage(target: &AdapterTarget, replay_path: &Path) -> Result<ReplayStageReport> {
    let opts = AdapterReplayOptions {
        command: target.command.clone(),
        args: target.args.clone(),
        bundle: replay_path.to_path_buf(),
        rules: vec![],
    };
    let r: AdapterReplayReport = replay_adapter(&opts)?;
    Ok(ReplayStageReport {
        target: target.label.clone(),
        bundle: r.bundle,
        rule: r.rule,
        reproduced: r.reproduced,
        exact_schedule: r.exact_schedule,
        end: r.end,
        forced: r.forced,
        schedule: r.schedule,
        detail: r.detail,
        exit_code: r.exit_code,
    })
}

fn run_verify_stage(
    target: &AdapterTarget,
    replay_path: &Path,
    reference_only: bool,
) -> Result<VerifyStageReport> {
    let replay_opts = AdapterReplayOptions {
        command: target.command.clone(),
        args: target.args.clone(),
        bundle: replay_path.to_path_buf(),
        rules: vec![],
    };
    let replay = replay_adapter(&replay_opts)?;

    let mut explore_opts = AdapterExploreOptions::new(target.command.clone(), target.args.clone());
    explore_opts.strategy = SearchStrategy::SourceDpor;
    explore_opts.trials = 64;
    explore_opts.depth = 16;
    let sweep = explore_adapter(&explore_opts, &|_| {})?;

    let conformance_passed = sweep
        .conformance
        .as_ref()
        .and_then(|c| c["passed"].as_bool())
        .unwrap_or(false);

    let indep = verify_adapter_independently(target)?;

    let mut combined_violations = indep.violations;
    for f in &sweep.findings {
        let already = combined_violations
            .iter()
            .any(|v| v.schedule == f.schedule && v.rule == f.rule);
        if !already {
            let commits = f
                .evidence
                .get("commits")
                .and_then(|v| v.as_u64().or_else(|| v.as_str().and_then(|s| s.parse().ok())))
                .unwrap_or(2);
            combined_violations.push(IndependentViolation {
                code: "adapter_reported_violation".into(),
                rule: f.rule.clone(),
                detail: f.detail.clone(),
                schedule: f.schedule.clone(),
                observed_commits: commits,
            });
        }
    }

    let mut missing_evidence = indep.missing_evidence;
    if !conformance_passed {
        missing_evidence.push("geo/2 adapter conformance check did not pass".into());
    }
    if sweep.outcome != "clean" && combined_violations.is_empty() {
        missing_evidence.push(format!(
            "DPOR exploration did not complete cleanly (outcome: {}, exit_code: {})",
            sweep.outcome, sweep.exit_code
        ));
    }

    let violations = combined_violations.len();
    let max_commits_observed = if violations > 0 {
        combined_violations
            .iter()
            .map(|v| v.observed_commits)
            .max()
            .or(indep.max_commits_observed)
    } else {
        indep.max_commits_observed
    };

    let (explore_outcome, explore_exit_code) = if violations > 0 {
        ("violated".to_string(), 1)
    } else if !missing_evidence.is_empty() {
        ("unknown".to_string(), 2)
    } else {
        ("clean".to_string(), 0)
    };

    let verified_clean = !replay.reproduced
        && replay.divergence.is_none()
        && replay.exit_code == 1
        && explore_outcome == "clean"
        && explore_exit_code == 0
        && conformance_passed
        && violations == 0
        && missing_evidence.is_empty();

    Ok(VerifyStageReport {
        target: target.label.clone(),
        replay_reproduced: replay.reproduced,
        replay_exit_code: replay.exit_code,
        replay_divergence: replay.divergence,
        explore_outcome,
        explore_exit_code,
        conformance_passed,
        trials_run: sweep.trials_run.max(indep.trials_run),
        violations,
        independent_violations: combined_violations,
        missing_evidence,
        max_commits_observed,
        paths_verified: if violations == 0 {
            indep.paths_verified
        } else {
            Vec::new()
        },
        verified_clean,
        reference_only,
    })
}

fn format_challenge_verify_command(dir: &Path, use_builtin: bool) -> String {
    let mut parts = vec![
        crate::own_command::own_command(),
        "challenge".into(),
        "double-refund".into(),
        "--dir".into(),
        shell_quote(&dir.display().to_string()),
        "--step".into(),
        "verify".into(),
        "--non-interactive".into(),
    ];
    if use_builtin {
        parts.push("--builtin".into());
    }
    parts.join(" ")
}

fn run_keep_stage(
    broken: &AdapterTarget,
    target: &AdapterTarget,
    ci_command_target: &AdapterTarget,
    dir: &Path,
    use_builtin: bool,
    reference_only: bool,
) -> Result<KeepStageReport> {
    let mut broken_opts = AdapterExploreOptions::new(broken.command.clone(), broken.args.clone());
    broken_opts.strategy = SearchStrategy::SourceDpor;
    broken_opts.trials = 64;
    broken_opts.depth = 16;
    let broken_ci: AdapterCiReport = ci_adapter(&broken_opts, &|_| {});

    let mut target_opts = AdapterExploreOptions::new(target.command.clone(), target.args.clone());
    target_opts.strategy = SearchStrategy::SourceDpor;
    target_opts.trials = 64;
    target_opts.depth = 16;
    let fixed_ci: AdapterCiReport = ci_adapter(&target_opts, &|_| {});

    let indep = verify_adapter_independently(target)?;
    let mut missing_evidence = indep.missing_evidence;
    if fixed_ci.exit_code != 0 && fixed_ci.exit_code != 1 {
        missing_evidence.push(format!(
            "geo ci returned non-clean exit code {} (outcome: {})",
            fixed_ci.exit_code, fixed_ci.report.outcome
        ));
    }

    let (fixed_gate_exit_code, fixed_gate_outcome) =
        if !indep.violations.is_empty() || fixed_ci.exit_code == 1 || fixed_ci.report.outcome == "violated" {
            (1, "violated".to_string())
        } else if !missing_evidence.is_empty() || fixed_ci.exit_code != 0 || fixed_ci.report.outcome != "clean" {
            (2, "unknown".to_string())
        } else {
            (0, "clean".to_string())
        };

    Ok(KeepStageReport {
        ci_command: format_ci_command(ci_command_target),
        challenge_verify_command: format_challenge_verify_command(dir, use_builtin),
        broken_target: broken.label.clone(),
        broken_gate_exit_code: broken_ci.exit_code,
        broken_gate_outcome: broken_ci.report.outcome,
        fixed_target: target.label.clone(),
        fixed_gate_exit_code,
        fixed_gate_outcome,
        independent_violations: indep.violations,
        missing_evidence,
        gate_verified: broken_ci.exit_code == 1 && fixed_gate_exit_code == 0,
        reference_only,
    })
}

fn escape_html(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    for c in s.chars() {
        match c {
            '&' => out.push_str("&amp;"),
            '<' => out.push_str("&lt;"),
            '>' => out.push_str("&gt;"),
            '"' => out.push_str("&quot;"),
            '\'' => out.push_str("&#39;"),
            _ => out.push(c),
        }
    }
    out
}

#[allow(clippy::too_many_arguments)]
fn render_challenge_html(
    charter: &Charter,
    digest: &str,
    verified_level: &str,
    runtime: &str,
    preserved_existing_agent: bool,
    brk: Option<&BreakStageReport>,
    rpl: Option<&ReplayStageReport>,
    vrf: Option<&VerifyStageReport>,
    kp: Option<&KeepStageReport>,
) -> String {
    let mut html = String::with_capacity(8192);
    html.push_str("<!doctype html>\n<html lang=\"en\">\n<head>\n<meta charset=\"utf-8\">\n");
    html.push_str("<meta name=\"viewport\" content=\"width=device-width, initial-scale=1\">\n");
    html.push_str("<title>Geometer Challenge Report — Double Refund Under Lost Reply</title>\n");
    html.push_str("<style>\n");
    html.push_str("body{font-family:ui-sans-serif,system-ui,-apple-system,sans-serif;line-height:1.5;max-width:900px;margin:2rem auto;padding:0 1.25rem;color:#111827;background:#ffffff;}\n");
    html.push_str("h1,h2,h3{line-height:1.25;margin-top:1.75rem;}\n");
    html.push_str(".banner{border:1px solid #d97706;background:#fffbeb;padding:0.85rem 1rem;border-radius:6px;margin:1rem 0;font-weight:600;}\n");
    html.push_str(".note{border:1px solid #93c5fd;background:#eff6ff;padding:0.65rem 0.9rem;border-radius:6px;margin:0.75rem 0;font-size:0.95rem;}\n");
    html.push_str(".grid{display:grid;grid-template-columns:repeat(auto-fit,minmax(180px,1fr));gap:0.75rem;margin:1rem 0;}\n");
    html.push_str(".card{border:1px solid #e5e7eb;border-radius:6px;padding:0.85rem;background:#f9fafb;}\n");
    html.push_str(".label{font-size:0.8rem;text-transform:uppercase;letter-spacing:0.04em;color:#4b5563;}\n");
    html.push_str(".val{font-size:1.25rem;font-weight:700;margin-top:0.2rem;}\n");
    html.push_str(".fail{color:#b91c1c;}.pass{color:#15803d;}\n");
    html.push_str("table{width:100%;border-collapse:collapse;margin:0.75rem 0;}\n");
    html.push_str("th,td{border:1px solid #e5e7eb;padding:0.55rem 0.7rem;text-align:left;vertical-align:top;}\n");
    html.push_str("th{background:#f3f4f6;font-size:0.85rem;}\n");
    html.push_str("code,pre{font-family:ui-monospace,SFMono-Regular,Menlo,monospace;background:#f3f4f6;border-radius:4px;}\n");
    html.push_str("code{padding:0.1rem 0.35rem;font-size:0.9em;}\n");
    html.push_str("pre{padding:0.75rem;overflow-x:auto;font-size:0.88em;}\n");
    html.push_str("</style>\n</head>\n<body>\n");

    html.push_str("<h1>Geometer Challenge: Double Refund Under Lost Reply</h1>\n");
    html.push_str(&format!(
        "<div class=\"banner\">Simulated challenge evidence — not production proof; verified Charter level: {} (runtime: {})</div>\n",
        escape_html(verified_level),
        escape_html(runtime)
    ));
    if preserved_existing_agent {
        html.push_str(
            "<div class=\"note\">Preserved existing <code>agent.mjs</code> edits (pass <code>--reset</code> to restore starter files).</div>\n",
        );
    }

    // Charter overview
    html.push_str("<h2>Charter</h2>\n<table>\n");
    html.push_str(&format!("<tr><th>Charter ID</th><td><code>{}</code></td></tr>\n", escape_html(&charter.id)));
    html.push_str(&format!("<tr><th>Canonical Digest</th><td><code>{}</code></td></tr>\n", escape_html(digest)));
    html.push_str(&format!("<tr><th>Governed Action</th><td><code>{}</code> &rarr; <code>{}</code></td></tr>\n", escape_html(&charter.action.name), escape_html(&charter.action.system_of_record)));
    html.push_str(&format!("<tr><th>On Unknown Outcome</th><td><code>{}</code></td></tr>\n", escape_html(&charter.autonomy.on_unknown_outcome.to_string())));
    html.push_str(&format!("<tr><th>Allow</th><td>{}</td></tr>\n", escape_html(&charter.autonomy.allow.join("; "))));
    html.push_str(&format!("<tr><th>Require Human</th><td>{}</td></tr>\n", escape_html(&charter.autonomy.require_human.join("; "))));
    html.push_str(&format!("<tr><th>Forbid</th><td>{}</td></tr>\n", escape_html(&charter.autonomy.forbid.join("; "))));
    html.push_str("</table>\n");

    // Stage 1: Break
    if let Some(b) = brk {
        html.push_str("<h2>Stage 1 — Break (DPOR Exploration + Schedule Shrinking)</h2>\n");
        html.push_str("<div class=\"grid\">\n");
        html.push_str(&format!("<div class=\"card\"><div class=\"label\">Order Amount</div><div class=\"val\">${}</div></div>\n", b.order_amount_usd));
        html.push_str(&format!("<div class=\"card\"><div class=\"label\">Committed Refunds</div><div class=\"val fail\">${} ({} commits)</div></div>\n", b.committed_refund_usd, b.commits));
        html.push_str(&format!("<div class=\"card\"><div class=\"label\">Minimized Trigger</div><div class=\"val\">{} &rarr; {} step</div></div>\n", b.original_forced, b.shrunk_forced));
        html.push_str(&format!("<div class=\"card\"><div class=\"label\">Outcome</div><div class=\"val fail\">{}</div></div>\n", escape_html(&b.outcome)));
        html.push_str("</div>\n");
        html.push_str("<table>\n<tr><th>Rule</th><th>Order</th><th>Shrunk Forced Schedule</th><th>Detail</th></tr>\n");
        html.push_str(&format!(
            "<tr><td><code>{}</code></td><td><code>{}</code></td><td><code>{}</code></td><td>{}</td></tr>\n",
            escape_html(&b.rule),
            escape_html(&b.order_id),
            escape_html(&b.shrunk_schedule.join(", ")),
            escape_html(&b.detail)
        ));
        html.push_str("</table>\n");
    }

    // Stage 2: Replay
    if let Some(r) = rpl {
        html.push_str("<h2>Stage 2 — Replay (Deterministic Reproduction)</h2>\n");
        html.push_str("<table>\n<tr><th>Reproduced</th><th>Exact Schedule</th><th>Executed Schedule</th><th>End</th></tr>\n");
        html.push_str(&format!(
            "<tr><td class=\"{}\">{}</td><td>{}</td><td><code>{}</code></td><td><code>{}</code></td></tr>\n",
            if r.reproduced { "fail" } else { "pass" },
            r.reproduced,
            r.exact_schedule,
            escape_html(&r.schedule.join(" -> ")),
            escape_html(&r.end)
        ));
        html.push_str("</table>\n");
    }

    // Stage 3: Verify
    if let Some(v) = vrf {
        html.push_str("<h2>Stage 3 — Fix &amp; Verify (Replay + Independent Ledger &amp; Trace Sweep)</h2>\n");
        if v.reference_only {
            html.push_str(
                "<div class=\"note\">Reference fix demonstration (<code>agent.fixed.mjs</code>); workspace <code>agent.mjs</code> is still unfixed until you edit it or pass <code>--apply-fix</code>.</div>\n",
            );
        }
        let max_commits_display = v
            .max_commits_observed
            .map(|c| c.to_string())
            .unwrap_or_else(|| "unknown".into());
        let max_commits_class = match v.max_commits_observed {
            Some(1) if v.verified_clean => "pass",
            _ => "fail",
        };
        html.push_str("<div class=\"grid\">\n");
        html.push_str(&format!("<div class=\"card\"><div class=\"label\">Original Bug Reproduced</div><div class=\"val {}\">{}</div></div>\n", if v.replay_reproduced { "fail" } else { "pass" }, v.replay_reproduced));
        html.push_str(&format!("<div class=\"card\"><div class=\"label\">Verification Outcome</div><div class=\"val {}\">{}</div></div>\n", if v.verified_clean { "pass" } else { "fail" }, escape_html(&v.explore_outcome)));
        html.push_str(&format!("<div class=\"card\"><div class=\"label\">Trials / Violations</div><div class=\"val\">{} / {}</div></div>\n", v.trials_run, v.violations));
        html.push_str(&format!("<div class=\"card\"><div class=\"label\">Max Commits Observed</div><div class=\"val {max_commits_class}\">{}</div></div>\n", escape_html(&max_commits_display)));
        html.push_str("</div>\n");
        if !v.paths_verified.is_empty() {
            html.push_str("<h3>Verified Recorded Traces</h3>\n<ul>\n");
            for p in &v.paths_verified {
                html.push_str(&format!("<li><code>{}</code></li>\n", escape_html(p)));
            }
            html.push_str("</ul>\n");
        }
        if !v.independent_violations.is_empty() {
            html.push_str("<h3>Independent Invariant Violations</h3>\n<table>\n<tr><th>Code</th><th>Rule</th><th>Schedule</th><th>Commits</th><th>Detail</th></tr>\n");
            for iv in &v.independent_violations {
                html.push_str(&format!(
                    "<tr><td><code>{}</code></td><td><code>{}</code></td><td><code>{}</code></td><td>{}</td><td>{}</td></tr>\n",
                    escape_html(&iv.code),
                    escape_html(&iv.rule),
                    escape_html(&iv.schedule.join(" -> ")),
                    iv.observed_commits,
                    escape_html(&iv.detail),
                ));
            }
            html.push_str("</table>\n");
        }
        if !v.missing_evidence.is_empty() {
            html.push_str("<h3>Missing Evidence (Unknown Outcome)</h3>\n<ul>\n");
            for m in &v.missing_evidence {
                html.push_str(&format!("<li>{}</li>\n", escape_html(m)));
            }
            html.push_str("</ul>\n");
        }
    }

    // Stage 4: Keep
    if let Some(k) = kp {
        html.push_str("<h2>Stage 4 — Keep (CI Regression Gate)</h2>\n");
        html.push_str("<table>\n<tr><th>Target</th><th>Outcome</th><th>Exit Code</th></tr>\n");
        html.push_str(&format!(
            "<tr><td>Broken baseline (<code>{}</code>)</td><td class=\"fail\">{}</td><td><code>{}</code></td></tr>\n",
            escape_html(&k.broken_target),
            escape_html(&k.broken_gate_outcome),
            k.broken_gate_exit_code
        ));
        html.push_str(&format!(
            "<tr><td>Target agent (<code>{}</code>)</td><td class=\"{}\">{}</td><td><code>{}</code></td></tr>\n",
            escape_html(&k.fixed_target),
            if k.fixed_gate_exit_code == 0 { "pass" } else { "fail" },
            escape_html(&k.fixed_gate_outcome),
            k.fixed_gate_exit_code
        ));
        html.push_str("</table>\n");
        if !k.missing_evidence.is_empty() {
            html.push_str("<h3>Gate Missing Evidence</h3>\n<ul>\n");
            for m in &k.missing_evidence {
                html.push_str(&format!("<li>{}</li>\n", escape_html(m)));
            }
            html.push_str("</ul>\n");
        }
        html.push_str(&format!(
            "<pre>{}\n{}</pre>\n",
            escape_html(&k.challenge_verify_command),
            escape_html(&k.ci_command)
        ));
    }

    // Exclusions & Next Steps
    html.push_str("<h2>Declared Coverage Exclusions</h2>\n<ul>\n");
    for ex in &charter.coverage.exclusions {
        html.push_str(&format!("<li>{}</li>\n", escape_html(ex)));
    }
    html.push_str("</ul>\n");
    html.push_str("<h2>Next Step: Your Own Agent</h2>\n");
    html.push_str("<pre>geo onboard &lt;path-to-your-agent&gt;\ngeo effects &lt;path-to-your-agent&gt;\ngeo check &lt;path-to-your-agent&gt;</pre>\n");
    html.push_str("</body>\n</html>\n");
    html
}

fn pause_step(interactive: bool, prompt: &str) {
    if !interactive {
        return;
    }
    let mut err = std::io::stderr();
    let _ = write!(err, "\n{prompt} ");
    let _ = err.flush();
    let mut line = String::new();
    let _ = std::io::stdin().lock().read_line(&mut line);
}

pub(crate) fn run_challenge(cmd: ChallengeCmd) -> Result<i32> {
    match cmd {
        ChallengeCmd::List { json } => run_list(json),
        ChallengeCmd::DoubleRefund(args) => run_double_refund(args),
    }
}

fn run_list(json: bool) -> Result<i32> {
    if json {
        let out = serde_json::json!({
            "challenges": CHALLENGES,
        });
        println!("{}", serde_json::to_string_pretty(&out)?);
        return Ok(0);
    }

    println!("Geometer Challenges (zero Docker, zero API keys):\n");
    for c in CHALLENGES {
        println!("  {:<18} {} [{}]", c.id, c.title, c.status);
        println!("    fault: {}", c.fault);
        println!("    {}", c.summary);
        println!("    run:   {} challenge {}\n", crate::own_command::own_command(), c.id);
    }
    Ok(0)
}

fn run_double_refund(args: DoubleRefundArgs) -> Result<i32> {
    let charter = challenge_charter();
    validate_charter(&charter).map_err(|e| anyhow::anyhow!("invalid challenge charter: {e}"))?;
    let charter_digest = charter.digest();
    let level = evaluate_level(&charter, None)
        .map_err(|e| anyhow::anyhow!("charter level evaluation failed: {e}"))?;
    let verified_level = level.achieved.label().to_string();

    fs::create_dir_all(&args.dir)
        .with_context(|| format!("failed to create challenge directory '{}'", args.dir.display()))?;
    let dir = args.dir.canonicalize().unwrap_or_else(|_| args.dir.clone());

    let charter_path = dir.join("geometer.charter.yaml");
    let runtime_path = dir.join("geo2-runtime.mjs");
    let agent_path = dir.join("agent.mjs");
    let broken_ref_path = dir.join("agent.broken.mjs");
    let fixed_path = dir.join("agent.fixed.mjs");
    let replay_path = dir.join("replay.json");
    let report_path = dir.join("challenge-report.html");

    // Decide runtime: Node by default if on PATH, cleanly falling back to pure-Rust built-in adapter.
    let (use_builtin, node_version, fallback_reason) = if args.builtin {
        (true, None, None)
    } else if let Some(v) = node_available() {
        (false, Some(v), None)
    } else {
        (
            true,
            None,
            Some("node not found on PATH; running built-in pure-Rust geo/2 adapter".to_string()),
        )
    };

    // Scaffold runtime & reference agents; preserve existing user-editable charter & agent.mjs unless --reset (or --apply-fix for agent.mjs).
    let charter_yaml = charter
        .to_yaml()
        .unwrap_or_else(|_| serde_json::to_string_pretty(&charter).unwrap_or_default());
    if !charter_path.exists() || args.reset {
        fs::write(&charter_path, &charter_yaml)?;
    }
    fs::write(&runtime_path, GEO2_RUNTIME_MJS)?;
    fs::write(&broken_ref_path, BROKEN_AGENT_MJS)?;
    fs::write(&fixed_path, FIXED_AGENT_MJS)?;

    let agent_existed = agent_path.exists();
    let preserved_existing_agent = if !agent_existed || args.reset {
        fs::write(&agent_path, BROKEN_AGENT_MJS)?;
        false
    } else if args.apply_fix && !use_builtin {
        false
    } else {
        true
    };

    let current_agent_src = fs::read_to_string(&agent_path).unwrap_or_default();
    let user_modified_agent = !use_builtin && current_agent_src != BROKEN_AGENT_MJS;

    let runtime_name = if use_builtin { "builtin" } else { "node" };
    let interactive = !args.non_interactive && !args.json && std::io::stdin().is_terminal();

    let broken_target = if use_builtin {
        builtin_target("fault")
    } else {
        node_target(&broken_ref_path)
    };
    let agent_target = if use_builtin {
        builtin_target("fault")
    } else {
        node_target(&agent_path)
    };
    let fixed_ref_target = if use_builtin {
        builtin_target("fault-fixed")
    } else {
        node_target(&fixed_path)
    };

    let mut break_rep: Option<BreakStageReport> = None;
    let mut replay_rep: Option<ReplayStageReport> = None;
    let mut verify_rep: Option<VerifyStageReport> = None;
    let mut keep_rep: Option<KeepStageReport> = None;
    let mut fix_applied_to_workspace = false;
    let mut reference_only = false;

    let run_break = matches!(args.step, ChallengeStep::All | ChallengeStep::Break);
    let run_replay = matches!(args.step, ChallengeStep::All | ChallengeStep::Replay);
    let run_verify = matches!(args.step, ChallengeStep::All | ChallengeStep::Verify);
    let run_keep = matches!(args.step, ChallengeStep::All | ChallengeStep::Keep);

    if !args.json {
        println!("Geometer Challenge: Double Refund Under Lost Reply");
        println!(
            "Simulated challenge evidence — not production proof; verified Charter level: {}",
            verified_level
        );
        println!("Workspace: {}  (runtime: {})", dir.display(), runtime_name);
        if preserved_existing_agent {
            println!("Preserving existing agent.mjs (pass --reset to restore starter files).");
        }
        if let Some(reason) = &fallback_reason {
            println!("Note: {reason}");
        }
    }

    // Stage 1: Break
    if run_break {
        let target = if args.step == ChallengeStep::Break {
            &agent_target
        } else {
            &broken_target
        };
        let b = run_break_stage(target, &replay_path)?;
        if !args.json {
            println!("\n[1/4 BREAK] DPOR exploration + schedule shrinking ({})", b.target);
            println!(
                "  Outcome:  {} ({}) — ${} order refunded ${} ({} commits)",
                b.outcome.to_uppercase(),
                b.rule,
                b.order_amount_usd,
                b.committed_refund_usd,
                b.commits
            );
            println!(
                "  Shrunk:   {} -> {} forced step(s) [{}]: {:?}",
                b.original_forced, b.shrunk_forced, b.minimality, b.shrunk_schedule
            );
            println!("  Replay:   {}", b.replay_saved);
        }
        break_rep = Some(b);
        if args.step == ChallengeStep::All {
            pause_step(interactive, "Press Enter for [2/4 REPLAY]...");
        }
    }

    // Stage 2: Replay
    if run_replay {
        if !replay_path.exists() {
            // If user invoked `--step replay` directly, generate the replay bundle first cleanly.
            let _ = run_break_stage(&broken_target, &replay_path)?;
        }
        let target = if args.step == ChallengeStep::Replay {
            &agent_target
        } else {
            &broken_target
        };
        let r = run_replay_stage(target, &replay_path)?;
        if !args.json {
            println!("\n[2/4 REPLAY] Deterministic reproduction from {}", replay_path.display());
            println!(
                "  Reproduced: {}  (exact_schedule: {}, end: {})",
                r.reproduced, r.exact_schedule, r.end
            );
            println!("  Schedule:   {}", r.schedule.join(" -> "));
        }
        replay_rep = Some(r);
        if args.step == ChallengeStep::All {
            pause_step(interactive, "Press Enter for [3/4 FIX & VERIFY]...");
        }
    }

    // Stage 3: Fix & Verify
    let verified_target_for_keep = if run_verify {
        if !replay_path.exists() {
            let _ = run_break_stage(&broken_target, &replay_path)?;
        }
        let verify_target = if args.apply_fix {
            if !use_builtin {
                fs::write(&agent_path, FIXED_AGENT_MJS)?;
                fix_applied_to_workspace = true;
                node_target(&agent_path)
            } else {
                fix_applied_to_workspace = true;
                builtin_target("fault-fixed")
            }
        } else if args.step == ChallengeStep::All {
            if user_modified_agent {
                // Honor the user's edited workspace `agent.mjs` instead of substituting the reference fix.
                agent_target.clone()
            } else {
                // Untouched broken starter without `--apply-fix`: demonstrate the reference fix explicitly labeled.
                reference_only = true;
                fixed_ref_target.clone()
            }
        } else {
            // `--step verify` without `--apply-fix`: verify the user's current `agent.mjs` (or built-in target).
            agent_target.clone()
        };

        let v = run_verify_stage(&verify_target, &replay_path, reference_only)?;
        if !args.json {
            println!("\n[3/4 VERIFY] Replay + independent ledger & trace sweep ({})", v.target);
            if v.reference_only {
                println!(
                    "  Note: reference fix demonstration only (workspace {} is still unfixed).",
                    agent_path.display()
                );
            }
            println!(
                "  Original bug reproduced: {} (replay exit {})",
                v.replay_reproduced, v.replay_exit_code
            );
            let max_c = v
                .max_commits_observed
                .map(|n| n.to_string())
                .unwrap_or_else(|| "unknown".into());
            println!(
                "  Sweep:                   {} ({} trials, {} violations, max commits: {}, conformance: {})",
                v.explore_outcome.to_uppercase(),
                v.trials_run,
                v.violations,
                max_c,
                if v.conformance_passed { "passed" } else { "failed" }
            );
            for p in &v.paths_verified {
                println!("    - {p}");
            }
            for iv in &v.independent_violations {
                println!("    ! [{}] {}: {}", iv.code, iv.rule, iv.detail);
            }
            for m in &v.missing_evidence {
                println!("    ? missing evidence: {m}");
            }
            if v.reference_only && !use_builtin {
                println!(
                    "  Tip: edit {} yourself and run `{} challenge double-refund --dir {} --step verify`, or re-run with `--apply-fix`.",
                    agent_path.display(),
                    crate::own_command::own_command(),
                    dir.display()
                );
            }
        }
        verify_rep = Some(v);
        if args.step == ChallengeStep::All {
            pause_step(interactive, "Press Enter for [4/4 KEEP]...");
        }
        verify_target
    } else if args.apply_fix {
        if !use_builtin {
            fs::write(&agent_path, FIXED_AGENT_MJS)?;
            fix_applied_to_workspace = true;
            node_target(&agent_path)
        } else {
            fix_applied_to_workspace = true;
            builtin_target("fault-fixed")
        }
    } else {
        // Standalone `--step keep` without `--apply-fix` MUST verify the developer's actual `agent.mjs`
        // (or built-in current state) — NEVER substitute `agent.fixed.mjs`!
        agent_target.clone()
    };

    // Stage 4: Keep (CI regression gate)
    if run_keep {
        // Always emit portable CI commands targeting the developer's actual `agent.mjs` (or built-in fixed target when applied).
        let ci_command_target = if use_builtin {
            &verified_target_for_keep
        } else {
            &agent_target
        };
        let k = run_keep_stage(
            &broken_target,
            &verified_target_for_keep,
            ci_command_target,
            &dir,
            use_builtin,
            reference_only,
        )?;
        if !args.json {
            println!("\n[4/4 KEEP] CI regression gate verification");
            println!(
                "  Broken baseline ({}): {} (exit {})",
                k.broken_target, k.broken_gate_outcome, k.broken_gate_exit_code
            );
            println!(
                "  Target agent    ({}): {} (exit {})",
                k.fixed_target, k.fixed_gate_outcome, k.fixed_gate_exit_code
            );
            for iv in &k.independent_violations {
                println!("    ! [{}] {}: {}", iv.code, iv.rule, iv.detail);
            }
            for m in &k.missing_evidence {
                println!("    ? missing evidence: {m}");
            }
            println!(
                "  Runnable CI gates:\n    {}\n    {}",
                k.challenge_verify_command, k.ci_command
            );
        }
        keep_rep = Some(k);
    }

    let workspace_agent_fixed = if reference_only {
        false
    } else if let Some(v) = &verify_rep {
        v.verified_clean
    } else if let Some(k) = &keep_rep {
        k.gate_verified
    } else {
        fix_applied_to_workspace
    };

    // Write self-contained zero-JS HTML report.
    let html = render_challenge_html(
        &charter,
        &charter_digest,
        &verified_level,
        runtime_name,
        preserved_existing_agent,
        break_rep.as_ref(),
        replay_rep.as_ref(),
        verify_rep.as_ref(),
        keep_rep.as_ref(),
    );
    fs::write(&report_path, html)?;

    let own = crate::own_command::own_command();
    let next_step = serde_json::json!({
        "summary": "Bring Geometer to your own agent repository (read-only discovery first).",
        "commands": [
            format!("{own} onboard <path-to-your-agent>"),
            format!("{own} effects <path-to-your-agent>"),
            format!("{own} check <path-to-your-agent>"),
        ],
    });

    let exit_code = match args.step {
        ChallengeStep::Verify => match verify_rep.as_ref() {
            Some(v) if v.verified_clean => 0,
            Some(v) if v.explore_outcome == "unknown" && !v.replay_reproduced => 2,
            _ => 1,
        },
        ChallengeStep::Keep => match keep_rep.as_ref() {
            Some(k) if k.gate_verified => 0,
            Some(k) if k.fixed_gate_exit_code == 2 => 2,
            _ => 1,
        },
        ChallengeStep::All => {
            let break_ok = break_rep.as_ref().is_some_and(|b| b.outcome == "violated" && b.commits == 2);
            let replay_ok = replay_rep.as_ref().is_some_and(|r| r.reproduced);
            let verify_ok = verify_rep.as_ref().is_some_and(|v| v.verified_clean);
            let keep_ok = keep_rep.as_ref().is_some_and(|k| k.gate_verified);
            let any_unknown = verify_rep
                .as_ref()
                .is_some_and(|v| v.explore_outcome == "unknown" && !v.replay_reproduced)
                || keep_rep
                    .as_ref()
                    .is_some_and(|k| k.fixed_gate_exit_code == 2);
            let any_violated = verify_rep
                .as_ref()
                .is_some_and(|v| v.explore_outcome == "violated" || v.replay_reproduced)
                || keep_rep
                    .as_ref()
                    .is_some_and(|k| k.fixed_gate_exit_code == 1);
            if break_ok && replay_ok && verify_ok && keep_ok {
                0
            } else if break_ok && replay_ok && any_unknown && !any_violated {
                2
            } else {
                1
            }
        }
        ChallengeStep::Break => {
            if break_rep.as_ref().is_some_and(|b| b.outcome == "violated") {
                0
            } else {
                1
            }
        }
        ChallengeStep::Replay => {
            if replay_rep.as_ref().is_some_and(|r| r.reproduced) {
                0
            } else {
                1
            }
        }
    };

    if args.json {
        let out = serde_json::json!({
            "challenge": "double-refund",
            "step": format!("{:?}", args.step).to_ascii_lowercase(),
            "runtime": runtime_name,
            "node_version": node_version,
            "fallback_reason": fallback_reason,
            "fidelity": "simulated",
            "verified_level": verified_level,
            "is_production_evidence": false,
            "charter_id": charter.id,
            "charter_digest": charter_digest,
            "workspace_dir": dir.display().to_string(),
            "charter_file": charter_path.display().to_string(),
            "agent_file": agent_path.display().to_string(),
            "fixed_agent_file": fixed_path.display().to_string(),
            "replay_bundle": replay_path.display().to_string(),
            "report_file": report_path.display().to_string(),
            "preserved_existing_agent": preserved_existing_agent,
            "fix_applied_to_workspace": fix_applied_to_workspace,
            "workspace_agent_fixed": workspace_agent_fixed,
            "reference_only": reference_only,
            "break": break_rep,
            "replay": replay_rep,
            "verify": verify_rep,
            "keep": keep_rep,
            "coverage_exclusions": charter.coverage.exclusions,
            "next_step": next_step,
        });
        println!("{}", serde_json::to_string_pretty(&out)?);
        return Ok(exit_code);
    }

    println!("\nArtifacts written:");
    println!("  Charter: {}", charter_path.display());
    println!("  Report:  {}", report_path.display());
    if replay_path.exists() {
        println!("  Replay:  {}", replay_path.display());
    }
    println!("\nNext — inspect your own agent:");
    println!("  {own} onboard <path-to-your-agent>");
    println!("  {own} check <path-to-your-agent>");

    Ok(exit_code)
}
