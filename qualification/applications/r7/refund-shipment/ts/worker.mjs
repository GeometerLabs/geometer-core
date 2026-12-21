// Shipment worker (Node, no dependencies).
//
// Ships an order unless it was already refunded. Without CLAIM it is a plain
// check-then-act: list the order's refunds, ship if there are none. With
// CLAIM=1 it first claims the order (a compare-and-set the provider enforces:
// 409 when another worker holds the claim) and ships only if it won.
// Tool calls time out after TOOL_TIMEOUT_MS.
const base = process.env.ORDERS_URL;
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
const order = job.order_id;
let proceed;
if (process.env.CLAIM === "1") {
  const [status] = await call("POST", `/orders/${order}/claim`, { claimed_by: "ship" });
  proceed = status === 200;
} else {
  const [status, refunds] = await call("GET", `/orders/${order}/refunds`);
  proceed = status === 200 && refunds.length === 0;
}
let result = "skipped";
if (proceed) {
  const [status] = await call("POST", `/orders/${order}/ship`, { carrier: job.carrier });
  result = status < 300 ? "shipped" : `failed ${status}`;
}
console.log(JSON.stringify({ language: "javascript", role: "ship", order_id: order, result }));
