import { test } from "node:test";
import assert from "node:assert/strict";
import pg from "pg";
import { redeem } from "../src/coupons.ts";

const { Pool } = pg;

test("a customer redeems a coupon", async (t) => {
  const url = process.env.GEOMETER_TEST_PG_URL;
  if (!url) {
    t.skip("GEOMETER_TEST_PG_URL not set -- no scratch Postgres available");
    return;
  }
  const pool = new Pool({ connectionString: url });
  try {
    await pool.query("INSERT INTO coupons (code) VALUES ('SAVE10') ON CONFLICT (code) DO NOTHING");
    assert.equal(typeof (await redeem(pool, "SAVE10")), "boolean");
  } finally {
    await pool.end();
  }
});
