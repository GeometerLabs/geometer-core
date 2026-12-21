// Refund worker (Node, no dependencies) that survives a restart.
//
// Refunds one order and records a durable local receipt of it. When it starts
// it first looks for its own receipt: a request it already recorded is not
// refunded again. A process that dies between the provider's commit and the
// receipt has nothing recorded, so the restarted process starts the refund
// from scratch. By default it then redispatches the refund blindly; with
// RECONCILE=1 it first looks the order's refund up at the provider (a receipt
// lookup) and, when the provider already holds it, only records the receipt.
// Tool calls time out after TOOL_TIMEOUT_MS.
const payments = process.env.PAYMENTS_URL;
const receipts = process.env.RECEIPTS_URL;
const timeout = Number(process.env.TOOL_TIMEOUT_MS ?? "30000");

async function call(base, method, path, body) {
  const r = await fetch(base + path, {
    method,
    headers: { "content-type": "application/json" },
    body: body === undefined ? undefined : JSON.stringify(body),
    signal: AbortSignal.timeout(timeout),
  });
  return r.json().catch(() => null);
}

const job = JSON.parse(process.argv[2]);
const order = job.order_id;
const request = job.refund_request;
const done = await call(receipts, "GET", `/receipts/${request}`);
if (Array.isArray(done) && done.length > 0) {
  console.log(JSON.stringify({ language: "javascript", role: "refund", request, result: "already recorded" }));
  process.exit(0);
}
let result = "refunded";
const held = process.env.RECONCILE === "1" ? await call(payments, "GET", `/orders/${order}/refunds`) : [];
if (Array.isArray(held) && held.length > 0) {
  result = "found at the provider";
} else {
  await call(payments, "POST", "/refunds", { order_id: order, refund_request: request, amount: job.amount });
}
await call(receipts, "POST", "/receipts", { request, order_id: order });
console.log(JSON.stringify({ language: "javascript", role: "refund", request, result }));
