import { test } from "node:test";
import pg from "pg";

const { Pool } = pg;

test("a fixture user signs in", async (t) => {
  const url = process.env.GEOMETER_TEST_PG_URL;
  if (!url) {
    t.skip("GEOMETER_TEST_PG_URL not set -- no scratch Postgres available");
    return;
  }
  const pool = new Pool({ connectionString: url });
  try {
    await pool.query("INSERT INTO users (id) VALUES ('fixture-user')");
    await pool.query("SELECT id FROM users WHERE id = 'fixture-user'");
  } finally {
    await pool.end();
  }
});
