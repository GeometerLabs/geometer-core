// Fulfilment agent (Node, no dependencies).
//
// Ships an order of several lines in one call to the warehouse and retries a
// call that got no answer (a timeout, a dropped connection) up to
// AGENT_RETRIES times. The warehouse commits the lines one by one, so a call
// that failed part way has shipped some lines and not others. By default the
// retry repeats the request as it was; with IDEMPOTENT=1 it carries the
// order's shipment id as the provider's Idempotency-Key, which the warehouse
// applies to each line. Tool calls time out after TOOL_TIMEOUT_MS.
const base = process.env.WAREHOUSE_URL;
const retries = Number(process.env.AGENT_RETRIES ?? "1");
const timeout = Number(process.env.TOOL_TIMEOUT_MS ?? "30000");

const job = JSON.parse(process.argv[2]);
const headers = { "content-type": "application/json" };
if (process.env.IDEMPOTENT === "1") headers["idempotency-key"] = job.shipment_id;
const body = JSON.stringify({ items: job.items, carrier: job.carrier });
let attempts = 0;
let shipped = false;
for (let i = 0; i <= retries && !shipped; i++) {
  attempts++;
  try {
    const r = await fetch(`${base}/orders/${job.order_id}/shipments`, {
      method: "POST",
      headers,
      body,
      signal: AbortSignal.timeout(timeout),
    });
    shipped = r.status < 300;
  } catch {
    shipped = false; // no answer: ship again
  }
}
console.log(JSON.stringify({ language: "javascript", role: "fulfilment", order_id: job.order_id, attempts, shipped }));
