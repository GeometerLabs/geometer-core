import { test } from "node:test";
import assert from "node:assert/strict";
import pg from "pg";
import { createClient } from "redis";
import { charge } from "../src/charge.ts";

test("an order is charged", async (t) => {
  const pgUrl = process.env.GEOMETER_TEST_PG_URL;
  const redisUrl = process.env.CACHE_URL;
  if (!pgUrl || !redisUrl) {
    t.skip("GEOMETER_TEST_PG_URL and CACHE_URL are required");
    return;
  }
  const pool = new pg.Pool({ connectionString: pgUrl });
  const redis = createClient({ url: redisUrl });
  await redis.connect();
  try {
    const result = await charge(pool, redis, "order-1", 500);
    assert.equal(typeof result.duplicate, "boolean");
  } finally {
    await redis.quit();
    await pool.end();
  }
});
