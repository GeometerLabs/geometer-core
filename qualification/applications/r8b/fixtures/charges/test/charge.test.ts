import { test } from "node:test";
import assert from "node:assert/strict";
import pg from "pg";
import { resetTables } from "@geometer/adapter-pg";
import { PgStore, TABLES } from "../src/pg-store.ts";

const { Pool } = pg;

test("a single webhook delivery charges the order exactly once", async (t) => {
  const url = process.env.GEOMETER_TEST_PG_URL;
  if (!url) {
    t.skip("GEOMETER_TEST_PG_URL not set -- no scratch Postgres available");
    return;
  }

  const pool = new Pool({ connectionString: url });
  try {
    await resetTables(pool, TABLES);

    const fakeRuntime = {
      boundary: async (_input: unknown, execute: () => unknown) => execute(),
    } as unknown as import("@geometer/runtime").GeometerRuntime;
    const store = new PgStore(pool, fakeRuntime);
    const orderId = "order:1";
    const meta = { eventId: "e", actor: "test", operation: "test" };

    await store.placeOrder(meta, orderId);
    await store.chargeOrder(meta, orderId, 1000);

    assert.equal(await store.chargeCount(orderId), 1);
  } finally {
    await pool.end();
  }
});
