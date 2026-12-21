import { test } from "node:test";
import assert from "node:assert/strict";
import pg from "pg";
import { OrderStore } from "../src/store.ts";

const { Pool } = pg;

function connect(t: { skip: (m: string) => void }): pg.Pool | null {
  const url = process.env.GEOMETER_TEST_PG_URL;
  if (!url) {
    t.skip("GEOMETER_TEST_PG_URL not set -- no scratch Postgres available");
    return null;
  }
  return new Pool({ connectionString: url });
}

async function reset(pool: pg.Pool): Promise<void> {
  await pool.query("TRUNCATE TABLE orders RESTART IDENTITY CASCADE");
}

test("a refunded order is not shipped", async (t) => {
  const pool = connect(t);
  if (!pool) return;
  try {
    await reset(pool);
    const store = new OrderStore(pool);
    await store.checkout("order:refunded");
    await store.refund("order:refunded");
    await assert.rejects(store.adminCreateShipment("order:refunded"), /refunded/);
    assert.equal(await store.isShipped("order:refunded"), false);
  } finally {
    await pool.end();
  }
});

test("the worker ships an order while support refunds it", async (t) => {
  const pool = connect(t);
  if (!pool) return;
  try {
    await reset(pool);
    const store = new OrderStore(pool);
    await store.checkout("order:raced");
    await store.reserve("order:raced");
    await Promise.all([store.workerCreateShipment("order:raced"), store.refund("order:raced")]);
    assert.equal(await store.refundStatus("order:raced"), "refunded");
  } finally {
    await pool.end();
  }
});
