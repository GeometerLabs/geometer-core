import type { Pool } from "pg";
import type { GeometerRuntime } from "@geometer/runtime";
import { instrumentedQuery, postgresProjection, type InstrumentedQueryMeta } from "@geometer/adapter-pg";

export const TABLES = ["timers", "timer_fires"];

export class PgStore {
  readonly #pool: Pool;
  readonly #runtime: GeometerRuntime;

  constructor(pool: Pool, runtime: GeometerRuntime) {
    this.#pool = pool;
    this.#runtime = runtime;
  }

  async scheduleTimer(meta: InstrumentedQueryMeta, timerId: string): Promise<void> {
    await instrumentedQuery(this.#runtime, this.#pool, meta, "INSERT INTO timers (id, status) VALUES ($1, 'scheduled')", [
      timerId,
    ]);
  }

  async cancel(meta: InstrumentedQueryMeta, timerId: string): Promise<void> {
    await instrumentedQuery(
      this.#runtime,
      this.#pool,
      meta,
      "UPDATE timers SET status = 'cancelled' WHERE id = $1",
      [timerId],
    );
  }

  async fire(meta: InstrumentedQueryMeta, timerId: string, guardAgainstCancelled = false): Promise<void> {
    const sql = guardAgainstCancelled
      ? `INSERT INTO timer_fires (timer_id)
         SELECT $1 WHERE NOT EXISTS (SELECT 1 FROM timers WHERE id = $1 AND status = 'cancelled')
         RETURNING id`
      : "INSERT INTO timer_fires (timer_id) VALUES ($1) RETURNING id";
    await instrumentedQuery(this.#runtime, this.#pool, meta, sql, [timerId]);
  }

  async fireCount(timerId: string): Promise<number> {
    const result = await this.#pool.query("SELECT COUNT(*)::int AS count FROM timer_fires WHERE timer_id = $1", [
      timerId,
    ]);
    return result.rows[0].count;
  }

  async projectState(timerId: string): Promise<{ cancelled: boolean; fired: boolean }> {
    const projection = await postgresProjection(this.#pool, TABLES);
    const timer = (projection.timers as Array<{ id: string; status: string }>).find((t) => t.id === timerId);
    const fireCount = (projection.timer_fires as Array<{ timer_id: string }>).filter(
      (f) => f.timer_id === timerId,
    ).length;
    return { cancelled: timer?.status === "cancelled", fired: fireCount > 0 };
  }
}
