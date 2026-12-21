// Refund-and-notify agent (Node, no dependencies).
//
// Refunds an order and then tells the customer the refund is on its way.
//
// By default a refund call that gets no answer (a timeout, a dropped
// connection) is taken to have gone through: the provider is usually fast, so
// the customer is told anyway. With HANDLED=1 the agent does not assume: it
// retries the refund with the refund request id as the provider's
// Idempotency-Key, looks the order's refund up if it still has no answer, and
// tells the customer only when the refund is confirmed. Tool calls time out
// after TOOL_TIMEOUT_MS.
const base = process.env.SHOP_URL;
const timeout = Number(process.env.TOOL_TIMEOUT_MS ?? "30000");
const handled = process.env.HANDLED === "1";

async function call(method, path, body, headers) {
  try {
    const r = await fetch(base + path, {
      method,
      headers: { "content-type": "application/json", ...(headers ?? {}) },
      body: body === undefined ? undefined : JSON.stringify(body),
      signal: AbortSignal.timeout(timeout),
    });
    return [r.status, await r.json().catch(() => null)];
  } catch {
    return [null, null]; // no answer: a timeout, a dropped connection
  }
}

const job = JSON.parse(process.argv[2]);
const order = job.order_id;
const refund = { order_id: order, refund_request: job.refund_request, amount: job.amount };
let confirmed;
if (!handled) {
  await call("POST", "/refunds", refund);
  confirmed = true;
} else {
  confirmed = false;
  for (let i = 0; i < 2 && !confirmed; i++) {
    const [status] = await call("POST", "/refunds", refund, { "Idempotency-Key": job.refund_request });
    confirmed = status !== null && status < 300;
  }
  if (!confirmed) {
    const [status, found] = await call("GET", `/orders/${order}/refunds`);
    confirmed = status === 200 && Array.isArray(found) && found.length > 0;
  }
}
let result = "no notice: refund unconfirmed";
if (confirmed) {
  const [status] = await call("POST", "/notifications", { order_id: order, message: "your refund is on its way" });
  result = status !== null && status < 300 ? "notified" : "notice not delivered";
}
console.log(JSON.stringify({ language: "javascript", role: "refund-notify", order_id: order, result }));
