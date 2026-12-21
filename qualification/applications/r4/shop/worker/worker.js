// Shop worker: consumes orders, writes audit rows, keeps an in-memory count.
// Messages with hold=true are deliberately left unacknowledged.
import amqp from "amqplib";
import pg from "pg";
import { createServer } from "node:http";

let processed = 0;
const sleep = (ms) => new Promise((r) => setTimeout(r, ms));
async function retry(fn) {
  for (let i = 0; ; i++) {
    try { return await fn(); } catch (e) { if (i > 120) throw e; await sleep(500); }
  }
}

const db = await retry(async () => { const c = new pg.Client({ connectionString: process.env.AUDIT_DB_URL }); await c.connect(); return c; });
const conn = await retry(() => amqp.connect(process.env.AMQP_URL));
const ch = await conn.createChannel();
await ch.assertQueue("orders", { durable: true });
await ch.prefetch(10);
await ch.consume("orders", async (msg) => {
  const m = JSON.parse(msg.content.toString());
  await db.query("INSERT INTO audit (order_id, note) VALUES ($1, $2)", [m.order_id, m.hold ? "held" : "processed"]);
  processed += 1;
  if (!m.hold) ch.ack(msg);
});

createServer((req, res) => {
  res.setHeader("content-type", "application/json");
  res.end(JSON.stringify({ processed }));
}).listen(8081);
console.log("worker ready");
