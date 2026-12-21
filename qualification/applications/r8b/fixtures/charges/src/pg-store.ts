import type { Pool } from "pg";
import type { GeometerRuntime } from "@geometer/runtime";
import { instrumentedQuery, postgresProjection, type InstrumentedQueryMeta } from "@geometer/adapter-pg";

export const TABLES = ["orders", "charges"];

export class PgStore {
  readonly #pool: Pool;
  readonly #runtime: GeometerRuntime;

  constructor(pool: Pool, runtime: GeometerRuntime) {
    this.#pool = pool;
    this.#runtime = runtime;
  }

  async placeOrder(meta: InstrumentedQueryMeta, orderId: string): Promise<void> {
    await instrumentedQuery(this.#runtime, this.#pool, meta, "INSERT INTO orders (id) VALUES ($1)", [orderId]);
  }

  async chargeOrder(
    meta: InstrumentedQueryMeta,
    orderId: string,
    amountCents: number,
    guardAgainstDuplicate = false,
  ): Promise<void> {
    const sql = guardAgainstDuplicate
      ? `INSERT INTO charges (order_id, amount_cents)
         SELECT $1, $2 WHERE NOT EXISTS (SELECT 1 FROM charges WHERE order_id = $1)
         RETURNING id`
      : "INSERT INTO charges (order_id, amount_cents) VALUES ($1, $2) RETURNING id";
    await instrumentedQuery(this.#runtime, this.#pool, meta, sql, [orderId, amountCents]);
  }

  async chargeCount(orderId: string): Promise<number> {
    const result = await this.#pool.query("SELECT COUNT(*)::int AS count FROM charges WHERE order_id = $1", [
      orderId,
    ]);
    return result.rows[0].count;
  }

  async projectState(orderId: string): Promise<{ chargeCount: number }> {
    const projection = await postgresProjection(this.#pool, TABLES);
    const chargeCount = (projection.charges as Array<{ order_id: string }>).filter(
      (c) => c.order_id === orderId,
    ).length;
    return { chargeCount };
  }
}
