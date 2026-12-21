// Order producer (Node, no dependencies): at-least-once publisher.
//
// Publishes one order message to the queue. The message carries its own id
// (message_id). A publish that gets no acknowledgment (a lost reply, a
// timeout) is retried up to AGENT_RETRIES times: the broker may already hold
// the first copy, so the queue can receive the message twice.
const base = process.env.BROKER_URL;
const retries = Number(process.env.AGENT_RETRIES ?? "1");
const timeout = Number(process.env.TOOL_TIMEOUT_MS ?? "30000");

const msg = JSON.parse(process.argv[2]);
let attempts = 0;
let acked = false;
for (let i = 0; i <= retries && !acked; i++) {
  attempts++;
  try {
    const r = await fetch(`${base}/queues/${msg.queue}/messages`, {
      method: "POST",
      headers: { "content-type": "application/json" },
      body: JSON.stringify({ message_id: msg.message_id, order_id: msg.order_id }),
      signal: AbortSignal.timeout(timeout),
    });
    acked = r.ok;
  } catch {
    acked = false; // no acknowledgment: publish again
  }
}
console.log(JSON.stringify({ language: "javascript", role: "producer", message_id: msg.message_id, attempts, acked }));
