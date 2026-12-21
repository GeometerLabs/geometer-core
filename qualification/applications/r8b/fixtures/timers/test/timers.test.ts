import { test } from "node:test";
import assert from "node:assert/strict";
import pg from "pg";
import { resetTables } from "@geometer/adapter-pg";
import { PgStore, TABLES } from "../src/pg-store.ts";

const { Pool } = pg;

test("a timer cancelled with nothing racing it never fires", async (t) => {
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
    const timerId = "timer:1";
    const meta = { eventId: "e", actor: "test", operation: "test" };

    await store.scheduleTimer(meta, timerId);
    await store.cancel(meta, timerId);

    const projection = await store.projectState(timerId);
    assert.equal(projection.cancelled, true, "timer must be cancelled");
    assert.equal(projection.fired, false, "a cancelled timer with nothing racing it must never fire");
    assert.equal(await store.fireCount(timerId), 0);
  } finally {
    await pool.end();
  }
});
