// R5 store worker (Node): ships orders accepted by the API. It marks a
// placed order shipped and books a carrier in one transaction; an order
// that is no longer placed (e.g. cancelled meanwhile) is not shipped.
// The action id from the message is carried to the database as
// /*geo:action=<id>/deferred*/: work done later on behalf of that action.
import amqp from "amqplib";
import pg from "pg";

const sleep = (ms) => new Promise((r) => setTimeout(r, ms));
async function retry(fn) {
  for (let i = 0; ; i++) {
    try { return await fn(); } catch (e) { if (i > 120) throw e; await sleep(500); }
  }
}
const pool = new pg.Pool({ connectionString: process.env.DB_URL, max: 4 });
await retry(async () => (await pool.connect()).release());
const conn = await retry(() => amqp.connect(process.env.AMQP_URL));
const ch = await conn.createChannel();
await ch.assertQueue("shipments", { durable: true });
await ch.prefetch(4);
const work = Number(process.env.SHIP_WORK_MS ?? "300"); // carrier booking time inside the transaction
await ch.consume("shipments", async (msg) => {
  const m = JSON.parse(msg.content.toString());
  const tag = m.action && /^[A-Za-z0-9._:\/@+-]{1,180}$/.test(m.action) ? `/*geo:action=${m.action}/deferred*/ ` : "";
  const c = await pool.connect();
  try {
    await c.query("BEGIN");
    const r = await c.query(`${tag}UPDATE orders SET status = 'shipped' WHERE id = $1 AND status = 'placed'`, [m.order_id]);
    if (r.rowCount === 1) {
      await sleep(work);
      await c.query(`${tag}INSERT INTO shipments (order_id, carrier) VALUES ($1, $2)`, [m.order_id, "parcel-co"]);
    }
    await c.query("COMMIT");
  } catch (e) {
    await c.query("ROLLBACK").catch(() => {});
    console.error("ship failed", e.message);
  } finally {
    c.release();
  }
  ch.ack(msg);
});
console.log("worker ready");
