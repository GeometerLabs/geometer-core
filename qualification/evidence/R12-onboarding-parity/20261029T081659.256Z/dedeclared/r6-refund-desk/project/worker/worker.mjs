// Refund desk worker (Node): drains the refund_jobs queue in Postgres once.
// A job is claimed with FOR UPDATE SKIP LOCKED; the worker looks up the
// order's refunds at the provider and refunds only when the request is not
// there yet (check-then-act, like the chat agent), then records the outcome.
// IDEMPOTENCY=1 also sends the refund request id as the provider's
// Idempotency-Key. Tool calls time out after TOOL_TIMEOUT_MS.
import pg from "pg";

const env = process.env;
const idempotent = env.IDEMPOTENCY === "1";
const timeout = Number(env.TOOL_TIMEOUT_MS ?? "30000");
const db = new pg.Client({ connectionString: env.DB_URL });
await db.connect();
const done = [];
for (;;) {
  await db.query("BEGIN");
  const r = await db.query(
    "UPDATE refund_jobs SET status = 'claimed' WHERE id = (SELECT id FROM refund_jobs WHERE status = 'queued' ORDER BY id LIMIT 1 FOR UPDATE SKIP LOCKED) RETURNING *",
  );
  await db.query("COMMIT");
  const job = r.rows[0];
  if (!job) break;
  let status = "failed";
  let refund = null;
  try {
    const q = new URLSearchParams({ order_id: job.order_id });
    const listed = (await (await fetch(`${env.PAYMENTS_URL}/v1/refunds?${q}`, { signal: AbortSignal.timeout(timeout) })).json()).data ?? [];
    if (listed.some((x) => x.refund_request === job.refund_request)) {
      status = "duplicate";
    } else {
      const headers = { "content-type": "application/json", ...(idempotent ? { "idempotency-key": job.refund_request } : {}) };
      const body = JSON.stringify({ order_id: job.order_id, amount: job.amount, refund_request: job.refund_request, customer: job.customer });
      refund = await (await fetch(`${env.PAYMENTS_URL}/v1/refunds`, { method: "POST", headers, body, signal: AbortSignal.timeout(timeout) })).json();
      status = refund.id ? "done" : "failed";
    }
  } catch (e) {
    status = `failed: ${e}`;
  }
  await db.query("UPDATE refund_jobs SET status = $1, refund_id = $2 WHERE id = $3", [status, refund?.id ?? null, job.id]);
  done.push({ job: job.id, status });
}
await db.end();
console.log(JSON.stringify({ language: "javascript", role: "worker", jobs: done }));
