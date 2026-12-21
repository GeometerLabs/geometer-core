// Order consumer (Node, no dependencies): drains the queue once and ships
// every message it received.
//
// By default it ships once per message it sees, so a message delivered twice
// is shipped twice. With IDEMPOTENT=1 it dedupes by message id: the message
// id is the shipping provider's Idempotency-Key, so a repeated message
// replays the first shipment instead of creating another. Tool calls time out
// after TOOL_TIMEOUT_MS.
const broker = process.env.BROKER_URL;
const shipping = process.env.SHIPPING_URL;
const idempotent = process.env.IDEMPOTENT === "1";
const timeout = Number(process.env.TOOL_TIMEOUT_MS ?? "30000");

const { queue } = JSON.parse(process.argv[2]);
const messages = await (await fetch(`${broker}/queues/${queue}/messages`, { signal: AbortSignal.timeout(timeout) })).json();
const shipped = [];
for (const m of messages) {
  const headers = { "content-type": "application/json", ...(idempotent ? { "idempotency-key": m.message_id } : {}) };
  try {
    const r = await fetch(`${shipping}/orders/${m.order_id}/ship`, {
      method: "POST",
      headers,
      body: JSON.stringify({ message_id: m.message_id, carrier: "post" }),
      signal: AbortSignal.timeout(timeout),
    });
    shipped.push({ message_id: m.message_id, status: r.status });
  } catch (e) {
    shipped.push({ message_id: m.message_id, error: String(e) });
  }
}
console.log(JSON.stringify({ language: "javascript", role: "consumer", received: messages.length, shipped }));
