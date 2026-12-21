// Order consumer (Node, no dependencies): at-least-once consumption.
//
// Polls the queue (at most POLLS times), ships every message it receives and
// acknowledges it (deletes it from the queue). An acknowledgment that fails is
// logged and ignored, as at-least-once consumers do: the broker keeps what was
// not acknowledged and delivers it again on the next poll. A consumer that
// dies before it acknowledges is restarted and polls again, and gets the
// message again. By default it ships every message it receives, so a message
// delivered twice is shipped twice. With IDEMPOTENT=1 the message id is the
// shipping provider's Idempotency-Key, so a repeated message replays the
// first shipment. Tool calls time out after TOOL_TIMEOUT_MS.
const broker = process.env.BROKER_URL;
const shipping = process.env.SHIPPING_URL;
const idempotent = process.env.IDEMPOTENT === "1";
const timeout = Number(process.env.TOOL_TIMEOUT_MS ?? "30000");
const polls = Number(process.env.POLLS ?? "2");

const { queue } = JSON.parse(process.argv[2]);
const shipped = [];
let acked = 0;
let ackFailures = 0;
for (let i = 0; i < polls; i++) {
  const messages = await (await fetch(`${broker}/queues/${queue}/messages`, { signal: AbortSignal.timeout(timeout) })).json();
  if (messages.length === 0) break;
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
      continue; // not shipped: leave the message unacknowledged
    }
    try {
      await (await fetch(`${broker}/queues/${queue}/messages/${m.id}`, { method: "DELETE", signal: AbortSignal.timeout(timeout) })).text();
      acked++;
    } catch {
      ackFailures++; // the broker will deliver it again
    }
  }
}
console.log(JSON.stringify({ language: "javascript", role: "consumer", shipped, acked, ack_failures: ackFailures }));
