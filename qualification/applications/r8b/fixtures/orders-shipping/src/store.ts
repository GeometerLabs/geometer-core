import type { Pool } from "pg";

export class OrderStore {
  readonly #pool: Pool;

  constructor(pool: Pool) {
    this.#pool = pool;
  }

  async checkout(orderId: string): Promise<void> {
    await this.#pool.query("INSERT INTO orders (id, status, refund_status) VALUES ($1, 'placed', 'none')", [orderId]);
  }

  async refund(orderId: string): Promise<void> {
    await this.#pool.query("UPDATE orders SET refund_status = 'refunded' WHERE id = $1", [orderId]);
  }

  async refundStatus(orderId: string): Promise<string> {
    const result = await this.#pool.query<{ refund_status: string }>("SELECT refund_status FROM orders WHERE id = $1", [orderId]);
    return result.rows[0]!.refund_status;
  }

  async adminCreateShipment(orderId: string): Promise<void> {
    if ((await this.refundStatus(orderId)) === "refunded") {
      throw new Error(`order ${orderId} was refunded; refusing to ship`);
    }
    await this.#pool.query("UPDATE orders SET shipped = true WHERE id = $1", [orderId]);
  }

  async reserve(orderId: string): Promise<void> {
    await this.#pool.query("SELECT id FROM orders WHERE id = $1", [orderId]);
  }

  async workerCreateShipment(orderId: string): Promise<void> {
    await this.#pool.query("UPDATE orders SET shipped = true WHERE id = $1", [orderId]);
  }

  async isShipped(orderId: string): Promise<boolean> {
    const result = await this.#pool.query<{ shipped: boolean }>("SELECT shipped FROM orders WHERE id = $1", [orderId]);
    return result.rows[0]!.shipped;
  }
}
