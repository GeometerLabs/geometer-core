import type { Pool } from "pg";

interface KeyValue {
  set(key: string, value: string, options: { condition: "NX"; expiration: { type: "EX"; value: number } }): Promise<string | null>;
}

export async function charge(pool: Pool, redis: KeyValue, orderId: string, amount: number): Promise<{ duplicate: boolean }> {
  const acquired = await redis.set(`charge:${orderId}`, "1", { condition: "NX", expiration: { type: "EX", value: 60 } });
  if (acquired !== "OK") return { duplicate: true };
  await pool.query("INSERT INTO payments (order_id, amount) VALUES ($1, $2)", [orderId, amount]);
  return { duplicate: false };
}
