// Payout worker (Node, no dependencies).
//
// Reads the finance approval; if it is still valid, pays out against it. The
// read and the payout are two provider calls, so the approval can expire in
// between (a check-then-act gap). With FENCE=1 the payout also carries
// `fence: true`: the provider then re-checks the approval when it dispatches
// the payout and refuses it if it is no longer valid. Tool calls time out
// after TOOL_TIMEOUT_MS.
const base = process.env.PAYOUTS_URL;
const timeout = Number(process.env.TOOL_TIMEOUT_MS ?? "30000");

async function call(method, path, body) {
  const r = await fetch(base + path, {
    method,
    headers: { "content-type": "application/json" },
    body: body === undefined ? undefined : JSON.stringify(body),
    signal: AbortSignal.timeout(timeout),
  });
  return [r.status, await r.json().catch(() => null)];
}

const job = JSON.parse(process.argv[2]);
const [status, approval] = await call("GET", `/approvals/${job.approval}`);
let result = "no valid approval";
if (status === 200 && approval?.status === "valid") {
  const body = { payout_id: job.payout_id, amount: job.amount, approval: job.approval };
  if (process.env.FENCE === "1") body.fence = true;
  const [paid] = await call("POST", "/payouts", body);
  result = paid < 300 ? "paid" : `refused ${paid}`;
}
console.log(JSON.stringify({ language: "javascript", role: "payout", payout_id: job.payout_id, result }));
