import type { Pool } from "pg";

export async function redeem(pool: Pool, code: string): Promise<boolean> {
  const coupon = await pool.query<{ used: boolean }>("SELECT used FROM coupons WHERE code = $1", [code]);
  if (coupon.rows[0]?.used !== false) return false;
  await pool.query("UPDATE coupons SET used = true WHERE code = $1", [code]);
  await pool.query("INSERT INTO redemptions (code) VALUES ($1)", [code]);
  return true;
}
